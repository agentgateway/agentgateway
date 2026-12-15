use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::future::pending;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};

use arc_swap::ArcSwap;
use futures_util::SinkExt;
use indexmap::IndexMap;
use itertools::Itertools;
use rand::RngExt;
use rand::distr::Distribution;
use rand::distr::weighted::WeightedIndex;
use serde::ser::SerializeSeq;
use tokio::time::sleep_until;
use twox_hash::XxHash3_64;

use crate::types::discovery::{
	Endpoint, LoadBalancer, LoadBalancerMode, LoadBalancerScopes, Service, Workload,
};
use crate::*;

type EndpointKey = Strng;

// Fixed, non-secret domain separators for the two roles combined by rendezvous_hash. Using
// different seeds means identical session and endpoint bytes do not produce identical prehashes
// before they are XORed together. Any two distinct, fixed values would work; primality has no
// special significance here. We use XXHash's recognizable PRIME64_1 and PRIME64_2 values, which
// twox-hash declares inside its private xxhash3 module and therefore cannot be imported by users.
// Keep these stable across replicas and releases: changing either value remaps affinity assignments.
const AFFINITY_KEY_HASH_SEED: u64 = 0x9e37_79b1_85eb_ca87;
const ENDPOINT_KEY_HASH_SEED: u64 = 0xc2b2_ae3d_27d4_eb4f;

// Hash the arbitrary-length affinity value once per request. Endpoint selection then operates only
// on this u64 and the cached endpoint hashes below.
pub(crate) fn hash_affinity_key(value: &[u8]) -> u64 {
	XxHash3_64::oneshot_with_seed(AFFINITY_KEY_HASH_SEED, value)
}

fn hash_endpoint_key(value: &[u8]) -> u64 {
	XxHash3_64::oneshot_with_seed(ENDPOINT_KEY_HASH_SEED, value)
}

#[derive(Debug, Clone, Serialize)]
pub struct EndpointWithInfo<T> {
	pub endpoint: Arc<T>,
	pub info: Arc<EndpointInfo>,
	pub capacity: u32,
	/// Hash of the endpoint's stable key, computed with the endpoint so there is no uninitialized
	/// state. Affinity selection therefore needs only an integer mix per candidate.
	#[serde(skip)]
	endpoint_hash: u64,
}

impl<T> EndpointWithInfo<T> {
	fn new(key: &EndpointKey, ep: T) -> Self {
		Self::with_capacity(key, ep, 1)
	}

	fn with_capacity(key: &EndpointKey, ep: T, capacity: u32) -> Self {
		// Endpoint identities change far less often than requests arrive. Pay for XXH3 at creation
		// so the request hot path never reads and hashes an arbitrary-length endpoint key.
		Self {
			endpoint: Arc::new(ep),
			info: Default::default(),
			capacity,
			endpoint_hash: hash_endpoint_key(key.as_bytes()),
		}
	}
}

#[derive(Debug, Clone, Default)]
pub enum Sampler {
	/// Every endpoint has the default capacity of 1. No need for weighted sampling.
	#[default]
	Uniform,
	/// Weighted sampling by capacity via a cached prefix sum.
	Weighted(WeightedIndex<u64>),
	/// At least one endpoint is present, but total capacity is zero — every
	/// active endpoint is drained. Distinct from the zero-endpoints case,
	/// which keeps the default `Uniform` sampler.
	Drained,
}

impl Sampler {
	pub fn is_drained(&self) -> bool {
		matches!(self, Sampler::Drained)
	}
}

fn build_sampler<T>(active: &IndexMap<EndpointKey, EndpointWithInfo<T>>) -> Sampler {
	if active.is_empty() {
		return Sampler::default();
	}
	let mut all_ones = true;
	let mut any_nonzero = false;
	for ewi in active.values() {
		if ewi.capacity != 0 {
			any_nonzero = true;
		}
		if ewi.capacity != 1 {
			all_ones = false;
		}
	}
	if !any_nonzero {
		return Sampler::Drained;
	}
	if all_ones {
		return Sampler::Uniform;
	}

	let dist = WeightedIndex::new(active.values().map(|e| e.capacity as u64))
		.expect("non-empty, non-all-zero u64 weights cannot fail WeightedIndex::new");
	Sampler::Weighted(dist)
}

#[derive(Debug, Clone, Serialize)]
pub struct EndpointGroup<T> {
	active: IndexMap<EndpointKey, EndpointWithInfo<T>>,
	rejected: IndexMap<EndpointKey, EndpointWithInfo<T>>,
	#[serde(skip)]
	sampler: Sampler,
}

impl<T> EndpointGroup<T> {
	fn from_pools(
		active: IndexMap<EndpointKey, EndpointWithInfo<T>>,
		rejected: IndexMap<EndpointKey, EndpointWithInfo<T>>,
	) -> Self {
		let sampler = build_sampler(&active);
		Self {
			active,
			rejected,
			sampler,
		}
	}

	/// Promote an endpoint to active, removing any prior rejected entry under the same key.
	fn add(&mut self, key: EndpointKey, ep: EndpointWithInfo<T>) {
		self.rejected.swap_remove(&key);
		debug_assert_eq!(ep.endpoint_hash, hash_endpoint_key(key.as_bytes()));
		let cap = ep.capacity;
		self.active.insert(key, ep);
		self.update_sampler(Some(cap));
	}

	/// Remove an endpoint from both pools.
	fn remove(&mut self, key: &EndpointKey) {
		if self.active.swap_remove(key).is_some() || self.rejected.swap_remove(key).is_some() {
			self.update_sampler(None);
		}
	}

	/// Move an endpoint from active -> rejected (eviction). No-op if not active.
	fn evict(&mut self, key: EndpointKey) {
		if let Some(ep) = self.active.swap_remove(&key) {
			self.rejected.insert(key, ep);
			self.update_sampler(None);
		}
	}

	/// Move an endpoint from rejected -> active (uneviction). The closure mutates
	/// the endpoint info before re-insertion and returns whether promotion should
	/// proceed. No-op if not rejected.
	fn unevict(&mut self, key: EndpointKey, edit: impl FnOnce(&EndpointWithInfo<T>) -> bool) {
		if let Some(ep) = self.rejected.swap_remove(&key) {
			if edit(&ep) {
				let cap = ep.capacity;
				self.active.insert(key, ep);
				self.update_sampler(Some(cap));
			} else {
				self.rejected.insert(key, ep);
			}
		}
	}

	// rebuilds the sampler, unless the change is guaranteed to preserve the same distribution
	fn update_sampler(&mut self, added_ep_cap: Option<u32>) {
		let preserved = match (&self.sampler, added_ep_cap) {
			// change doesn't modify any capacity, still Uniform
			// this is the common case for unweighted EndpointGroups
			(Sampler::Uniform, Some(1)) => true,
			(Sampler::Uniform, None) => true,
			(Sampler::Drained, Some(0)) => true,
			(Sampler::Drained, None) if !self.active.is_empty() => true,

			// must rebuild
			_ => false,
		};
		if !preserved {
			self.sampler = build_sampler(&self.active);
		}
	}
}

impl<T> Default for EndpointGroup<T> {
	fn default() -> Self {
		EndpointGroup::<T> {
			active: IndexMap::new(),
			rejected: IndexMap::new(),
			sampler: Sampler::default(),
		}
	}
}

#[derive(Debug, Clone)]
pub struct EndpointSet<T> {
	buckets: Vec<Atomic<EndpointGroup<T>>>,
	tx_eviction: futures::channel::mpsc::Sender<EvictionEvent>,
	eviction_worker: Arc<EvictionWorkerState<T>>,

	// Updates to `buckets` are atomically swapped to make reads fast, but every writer does
	// load→modify→store, which races when two writers touch the same bucket concurrently.
	// action_mutex serializes all mutators: XDS add/delete, rebucket, and the eviction worker.
	// Readers don't take it — they just load_full the ArcSwap. The one exception is `has_matching`
	// (and `is_empty`), which takes it to confirm an empty scan.
	action_mutex: Arc<Mutex<()>>,
}
fn contains_target_port(
	ep: &Endpoint,
	svc_port: u16,
	target_port: u16,
	wanted_target: u16,
) -> bool {
	ep.port.values().any(|tp| *tp == wanted_target)
		|| (!ep.port.contains_key(&svc_port) && target_port > 0 && target_port == wanted_target)
}
struct Candidate {
	endpoint: Arc<Endpoint>,
	info: Arc<EndpointInfo>,
	workload: Arc<Workload>,
}

impl EndpointSet<Endpoint> {
	pub fn insert(&self, ep: Endpoint, dest_workload: &Workload, ranker: &LocalityRanker) {
		let bucket = match ranker.bucket_for(dest_workload) {
			Some(b) => b,
			None => return, // Strict mode mismatch — drop
		};
		let key = ep.workload_uid.clone();
		let ewi = EndpointWithInfo::with_capacity(&key, ep, dest_workload.capacity);
		self.event(EndpointEvent::Add(key, ewi, bucket))
	}

	pub fn select_endpoint(
		&self,
		workloads: &store::WorkloadStore,
		svc: &Service,
		svc_port: u16,
		override_dest: Option<SocketAddr>,
	) -> Option<(Arc<Endpoint>, ActiveHandle, Arc<Workload>)> {
		self.select_endpoint_with_affinity(workloads, svc, svc_port, override_dest, None)
	}

	pub fn select_endpoint_with_affinity(
		&self,
		workloads: &store::WorkloadStore,
		svc: &Service,
		svc_port: u16,
		override_dest: Option<SocketAddr>,
		affinity_key: Option<u64>,
	) -> Option<(Arc<Endpoint>, ActiveHandle, Arc<Workload>)> {
		let Some(target_port) = svc.ports.get(&svc_port).copied() else {
			debug!("service {} does not have port {}", svc.hostname, svc_port);
			return None;
		};

		let c = match override_dest {
			Some(o) => self.select_override(workloads, svc_port, target_port, o)?,
			None => {
				let (endpoint, info, workload) = self.select(affinity_key, |ewi, _| {
					let workload = viable(workloads, target_port, svc_port, &ewi.endpoint)?;
					Some((ewi.info.score(), workload))
				})?;
				Candidate {
					endpoint,
					info,
					workload: workload.clone(),
				}
			},
		};

		let handle = svc
			.endpoints
			.start_request(c.endpoint.workload_uid.clone(), &c.info);
		Some((c.endpoint, handle, c.workload))
	}

	/// Returns true when the set contains at least one endpoint eligible to serve `svc_port`
	/// under `viable`'s port rules: numeric `target_port` accepts any endpoint, while named
	/// `target_port == 0` requires an explicit per-endpoint mapping for `svc_port`.
	pub fn has_endpoint_for_port(&self, svc_port: u16, target_port: u16) -> bool {
		self.has_matching(|ep| endpoint_supports_port(ep, svc_port, target_port))
	}

	/// Explicit destination bypasses bucketing and health — search every endpoint
	/// (active + rejected) so an evicted-but-explicitly-targeted backend is still reachable.
	fn select_override(
		&self,
		workloads: &store::WorkloadStore,
		svc_port: u16,
		target_port: u16,
		o: SocketAddr,
	) -> Option<Candidate> {
		self.find_endpoint(|ep, info| {
			if !contains_target_port(ep, svc_port, target_port, o.port()) {
				return None;
			}
			let Some(wl) = workloads.find_uid(&ep.workload_uid) else {
				debug!("failed to fetch workload for {}", ep.workload_uid);
				return None;
			};
			if !wl.workload_ips.contains(&o.ip()) {
				return None;
			}
			Some(Candidate {
				endpoint: ep.clone(),
				info: info.clone(),
				workload: wl,
			})
		})
	}
}

/// Comparable score representations for the two HRW paths. `select` chooses one path for
/// the entire candidate set, so comparing different variants would indicate an implementation bug.
#[derive(Clone, Copy)]
enum RendezvousScore {
	/// Equal-capacity fast path: the largest mixed hash is the rendezvous winner.
	Unweighted(u64),
	/// Weighted HRW score; larger weights win a proportionally larger keyspace.
	Weighted(f64),
}

impl RendezvousScore {
	fn total_cmp(self, other: Self) -> Ordering {
		match (self, other) {
			(Self::Unweighted(a), Self::Unweighted(b)) => a.cmp(&b),
			(Self::Weighted(a), Self::Weighted(b)) => a.total_cmp(&b),
			_ => unreachable!("all candidates in a group use the same rendezvous score type"),
		}
	}
}

/// SplitMix64's finalizer, used as a fast deterministic hash of the two pre-hashed inputs. This is
/// the per-candidate hot path; XXH3 has already processed both arbitrary-length byte strings.
/// The hashes use separate seeds; with either fixed, XOR is a one-to-one translation of the other
/// and loses no entropy. SplitMix64 then avalanches the combined value.
#[inline]
fn rendezvous_hash(affinity_key: u64, endpoint_hash: u64) -> u64 {
	let mut value = affinity_key ^ endpoint_hash;
	// Constants and algorithm from https://rosettacode.org/wiki/Pseudo-random_numbers/Splitmix64
	value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
	value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
	value ^ (value >> 31)
}

fn weighted_rendezvous_score(affinity_key: u64, endpoint_hash: u64, weight: u32) -> f64 {
	let hash = rendezvous_hash(affinity_key, endpoint_hash);
	// Use the 53 bits exactly representable by f64 and place the value at the center of its bucket.
	// This maps into the open interval (0, 1), avoiding both ln(0) and division by -ln(1).
	let uniform = ((hash >> 11) as f64 + 0.5) / ((1_u64 << 53) as f64);
	// This is weighted rendezvous hashing's exponential-race score. Taking the maximum assigns an
	// endpoint a fraction of keys proportional to its weight while retaining minimal remapping when
	// the endpoint set changes.
	f64::from(weight) / -uniform.ln()
}

fn endpoint_supports_port(ep: &Endpoint, svc_port: u16, target_port: u16) -> bool {
	target_port != 0 || ep.port.contains_key(&svc_port)
}

fn viable<'a>(
	workloads: &'a store::WorkloadStore,
	target_port: u16,
	svc_port: u16,
	endpoint: &Arc<Endpoint>,
) -> Option<&'a Arc<Workload>> {
	let Some(wl) = workloads.find_uid_ref(&endpoint.workload_uid) else {
		debug!("failed to fetch workload for {}", endpoint.workload_uid);
		return None;
	};
	if !endpoint_supports_port(endpoint, svc_port, target_port) {
		trace!(
			"filter endpoint {}, no service port {}",
			endpoint.workload_uid, svc_port
		);
		return None;
	}
	if wl.capacity == 0 {
		trace!(
			"filter endpoint {}, workload {} capacity is 0",
			endpoint.workload_uid, wl.name
		);
		return None;
	}
	Some(wl)
}

/// Computes an endpoint's locality bucket from a service's `routing_preferences`.
/// Rank = length of the consecutive-matching prefix of preferences.
/// Bucket = `num_preferences - rank` (so bucket 0 = best match).
pub struct LocalityRanker<'a> {
	lb: Option<&'a LoadBalancer>,
	source: Option<&'a Workload>,
}

impl<'a> LocalityRanker<'a> {
	pub fn new(lb: Option<&'a LoadBalancer>, source: Option<&'a Workload>) -> Self {
		Self { lb, source }
	}

	/// Number of buckets needed. Modes that don't bucket (Standard/Passthrough) get 1 even if
	/// preferences are set, so every endpoint has somewhere to land.
	pub fn priority_levels(&self) -> usize {
		match self.lb {
			Some(lb) if Self::uses_buckets(lb) => lb.routing_preferences.len() + 1,
			_ => 1,
		}
	}

	/// Bucket index for the given destination workload. Lower = better match.
	/// Returns `None` for Strict-mode endpoints that don't fully match (should be dropped).
	/// If source is unknown, returns 0 so all endpoints stay reachable until rebucketed.
	pub fn bucket_for(&self, wl: &Workload) -> Option<usize> {
		if self.source.is_none() {
			return Some(0);
		}
		// Non-bucketing modes collapse to bucket 0 — preferences, if present, are ignored
		// instead of silently dropping endpoints into out-of-range buckets.
		if let Some(lb) = self.lb
			&& !Self::uses_buckets(lb)
		{
			return Some(0);
		}
		let rank = self.rank(wl)?;
		let n = self.lb.map(|lb| lb.routing_preferences.len()).unwrap_or(0);
		Some(n.saturating_sub(rank))
	}

	fn uses_buckets(lb: &LoadBalancer) -> bool {
		!matches!(
			lb.mode,
			LoadBalancerMode::Standard | LoadBalancerMode::Passthrough
		)
	}

	/// Returns the rank for this endpoint, or `None` if Strict mode requires full match and we
	/// did not reach it.
	pub fn rank(&self, wl: &Workload) -> Option<usize> {
		let (lb, src) = match (self.lb, self.source) {
			(Some(lb), Some(src)) => (lb, src),
			_ => return Some(0),
		};
		let mut rank = 0usize;
		for scope in &lb.routing_preferences {
			let matches = match scope {
				LoadBalancerScopes::Region => src.locality.region == wl.locality.region,
				LoadBalancerScopes::Zone => src.locality.zone == wl.locality.zone,
				LoadBalancerScopes::Subzone => src.locality.subzone == wl.locality.subzone,
				LoadBalancerScopes::Node => src.node == wl.node,
				LoadBalancerScopes::Cluster => src.cluster_id == wl.cluster_id,
				LoadBalancerScopes::Network => src.network == wl.network,
			};
			if matches {
				rank += 1;
			} else {
				break;
			}
		}
		if lb.mode == LoadBalancerMode::Strict && rank != lb.routing_preferences.len() {
			return None;
		}
		Some(rank)
	}
}

#[derive(Debug)]
pub enum EndpointEvent<T> {
	Add(EndpointKey, EndpointWithInfo<T>, usize),
	Delete(EndpointKey),
}

#[derive(Debug)]
pub enum EvictionEvent {
	Evict {
		key: EndpointKey,
		until: Instant,
		restore_health: Option<f64>,
	},
}

/// Entry for the uneviction heap. Ordered so the earliest `until` is popped first (min-heap via reversed Ord).
#[derive(Debug)]
struct UnevictEntry(Instant, EndpointKey, Option<f64>);

struct EvictionWorkerState<T> {
	buckets: Vec<Atomic<EndpointGroup<T>>>,
	action_mutex: Arc<Mutex<()>>,
	eviction_events: Mutex<Option<futures::channel::mpsc::Receiver<EvictionEvent>>>,
	started: AtomicBool,
}

impl<T> std::fmt::Debug for EvictionWorkerState<T> {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("EvictionWorkerState")
			.finish_non_exhaustive()
	}
}

trait EvictionStarter: std::fmt::Debug + Send + Sync {
	fn start(&self);
}

impl PartialEq for UnevictEntry {
	fn eq(&self, other: &Self) -> bool {
		self.0 == other.0 && self.1 == other.1
	}
}
impl Eq for UnevictEntry {}
impl PartialOrd for UnevictEntry {
	fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
		Some(self.cmp(other))
	}
}
impl Ord for UnevictEntry {
	fn cmp(&self, other: &Self) -> Ordering {
		// Reverse so earliest instant is "greater" and gets popped first from BinaryHeap (max-heap).
		other.0.cmp(&self.0).then_with(|| self.1.cmp(&other.1))
	}
}

impl<T: Clone + Sync + Send + 'static> EvictionStarter for EvictionWorkerState<T> {
	fn start(&self) {
		if self
			.started
			.compare_exchange(false, true, AtomicOrdering::AcqRel, AtomicOrdering::Acquire)
			.is_err()
		{
			return;
		}

		let Some(eviction_events) = self
			.eviction_events
			.lock()
			.expect("eviction worker receiver mutex poisoned")
			.take()
		else {
			return;
		};
		EndpointSet::<T>::worker(
			eviction_events,
			self.buckets.clone(),
			self.action_mutex.clone(),
		);
	}
}

impl<T: Clone + Sync + Send + 'static> Default for EndpointSet<T> {
	fn default() -> Self {
		Self::new_empty(1)
	}
}

impl<T: Clone + Sync + Send + 'static> EndpointSet<T> {
	pub fn new(initial_set: Vec<Vec<(EndpointKey, T)>>) -> Self {
		let buckets = initial_set
			.into_iter()
			.map(|items| {
				let active = IndexMap::from_iter(items.into_iter().map(|(key, endpoint)| {
					let endpoint = EndpointWithInfo::new(&key, endpoint);
					(key, endpoint)
				}));
				let eg = EndpointGroup::from_pools(active, IndexMap::new());
				Arc::new(ArcSwap::new(Arc::new(eg)))
			})
			.collect_vec();
		Self::new_with_buckets(buckets)
	}
	pub fn new_empty(priority_levels: usize) -> Self {
		// Each bucket needs its own ArcSwap; `vec![x; n]` would clone one Arc n times
		// and have every bucket share the same backing storage.
		Self::new_with_buckets((0..priority_levels).map(|_| Default::default()).collect())
	}
	fn new_with_buckets(buckets: Vec<Atomic<EndpointGroup<T>>>) -> Self {
		let (tx_eviction, rx_eviction) = futures::channel::mpsc::channel(1);
		let action_mutex = Arc::new(Mutex::new(()));
		let eviction_worker = Arc::new(EvictionWorkerState {
			buckets: buckets.clone(),
			action_mutex: action_mutex.clone(),
			eviction_events: Mutex::new(Some(rx_eviction)),
			started: AtomicBool::new(false),
		});
		Self {
			buckets,
			tx_eviction,
			eviction_worker,
			action_mutex,
		}
	}

	pub fn start_request(&self, key: Strng, info: &Arc<EndpointInfo>) -> ActiveHandle {
		info.start_request(key, self.tx_eviction.clone(), self.eviction_worker.clone())
	}

	fn find_bucket(&self, key: &EndpointKey) -> Option<Arc<EndpointGroup<T>>> {
		self.buckets.iter().find_map(|x| {
			let b = x.load_full();
			if b.active.contains_key(key) || b.rejected.contains_key(key) {
				Some(b)
			} else {
				None
			}
		})
	}

	fn find_bucket_atomic(
		buckets: &[Atomic<EndpointGroup<T>>],
		key: &EndpointKey,
	) -> Option<Atomic<EndpointGroup<T>>> {
		buckets.iter().find_map(|x| {
			let b = x.load_full();
			if b.active.contains_key(key) || b.rejected.contains_key(key) {
				Some(x.clone())
			} else {
				None
			}
		})
	}

	fn best_bucket(&self) -> Arc<EndpointGroup<T>> {
		// find the first bucket with healthy endpoints
		self
			.buckets
			.iter()
			.find_map(|x| {
				let b = x.load_full();
				if !b.active.is_empty() { Some(b) } else { None }
			})
			// TODO: allow selecting across multiple buckets.
			.unwrap_or_else(|| self.buckets[0].load_full())
	}

	/// Returns true when no bucket holds an endpoint. Ejected endpoints count, because `select`
	/// falls back to them.
	///
	/// A non-empty scan returns without locking. An empty scan is confirmed under the mutation
	/// lock, because `rebucket` can briefly leave every bucket empty while moving an endpoint.
	pub fn is_empty(&self) -> bool {
		!self.has_matching(|_| true)
	}

	/// Returns true when any bucket holds an endpoint matching `predicate`. Ejected endpoints
	/// count, because `select` falls back to them.
	///
	/// A matching scan returns without locking. A non-matching scan is confirmed under the
	/// mutation lock, because `rebucket` can briefly leave buckets without the endpoint while
	/// moving it between buckets.
	pub fn has_matching(&self, mut predicate: impl FnMut(&T) -> bool) -> bool {
		self.any(&mut predicate) || self.confirm_matching(predicate)
	}

	/// Rescans under the mutation lock, so an in-flight `rebucket` move has completed.
	fn confirm_matching(&self, predicate: impl FnMut(&T) -> bool) -> bool {
		let _mu = self.action_mutex.lock();
		self.any(predicate)
	}

	pub fn any<F>(&self, mut f: F) -> bool
	where
		F: FnMut(&T) -> bool,
	{
		for b in self.buckets.iter() {
			let bb = b.load_full();
			if bb.active.iter().any(|(_k, info)| f(info.endpoint.as_ref())) {
				return true;
			};
			if bb
				.rejected
				.iter()
				.any(|(_k, info)| f(info.endpoint.as_ref()))
			{
				return true;
			};
		}
		false
	}

	pub fn iter(&self) -> ActiveEndpointsIter<T> {
		ActiveEndpointsIter(self.best_bucket())
	}

	/// The mean health of the endpoints in the first bucket with an endpoint that is not evicted or
	/// drained, counting evicted endpoints as 0, or `None` when there is no such endpoint. Drained
	/// endpoints are excluded, matching `select`.
	pub fn mean_health(&self) -> Option<f64> {
		self.buckets.iter().find_map(|b| {
			let group = b.load();
			if group.sampler.is_drained() {
				return None;
			}
			let (active, total) = group
				.active
				.values()
				.filter(|e| e.capacity > 0)
				.fold((0usize, 0.0), |(n, sum), e| {
					(n + 1, sum + e.info.health_score())
				});
			let rejected = group.rejected.values().filter(|e| e.capacity > 0).count();
			(active > 0).then(|| total / (active + rejected) as f64)
		})
	}

	/// Selects an endpoint accepted by `usable`, which returns the endpoint's score. Its second
	/// argument is set for the last-resort scan.
	///
	/// Without an affinity key, two random endpoints are sampled from the best bucket (weighted by
	/// capacity) and the higher-scored usable one wins. Sampling with replacement (vs
	/// `rand::seq::index::sample`) keeps the worst endpoint reachable instead of starving it of
	/// traffic. Otherwise, the first bucket with a usable active endpoint wins, taking the
	/// higher-scored of two random usable endpoints or, with an affinity key, the rendezvous hash
	/// winner. Failing that, the last-resort scan does the same over every endpoint, including
	/// rejected ones.
	pub fn select<C>(
		&self,
		affinity_key: Option<u64>,
		usable: impl Fn(&EndpointWithInfo<T>, bool) -> Option<(f64, C)>,
	) -> Option<(Arc<T>, Arc<EndpointInfo>, C)> {
		if affinity_key.is_none() {
			let iter = self.iter();
			let index = iter.index();
			if !index.is_empty() {
				let mut rng = rand::rng();
				let picks = match iter.sampler() {
					Some(Sampler::Drained) => None,
					Some(Sampler::Weighted(dist)) => Some((dist.sample(&mut rng), dist.sample(&mut rng))),
					Some(Sampler::Uniform) | None => {
						let len = index.len();
						Some((rng.random_range(0..len), rng.random_range(0..len)))
					},
				};
				if let Some((a, b)) = picks {
					let last_resort = !iter.is_active_phase();
					let pick = |idx: usize| {
						let (_, ewi) = index.get_index(idx).expect("index already checked");
						let (score, c) = usable(ewi, last_resort)?;
						Some((ewi, score, c))
					};
					let found = [Some(a), (a != b).then_some(b)]
						.into_iter()
						.flatten()
						.filter_map(pick)
						.max_by(|x, y| x.1.total_cmp(&y.1));
					if let Some((ewi, _, c)) = found {
						return Some((ewi.endpoint.clone(), ewi.info.clone(), c));
					}
				}
			}
		}

		[false, true].into_iter().find_map(|last_resort| {
			self.buckets.iter().find_map(|bucket| {
				let group = bucket.load_full();
				if group.sampler.is_drained() {
					return None;
				}
				let endpoints = || {
					let rejected = last_resort.then(|| group.rejected.values());
					group.active.values().chain(rejected.into_iter().flatten())
				};
				let candidates = endpoints()
					.filter(|ewi| ewi.capacity > 0)
					.filter_map(|ewi| {
						let (score, c) = usable(ewi, last_resort)?;
						Some((ewi, score, c))
					});
				let (ewi, c) = match affinity_key {
					None => {
						let mut candidates = candidates.collect::<Vec<_>>();
						if candidates.is_empty() {
							return None;
						}
						let mut rng = rand::rng();
						let a = rng.random_range(0..candidates.len());
						let b = rng.random_range(0..candidates.len());
						let best = if candidates[a].1 >= candidates[b].1 {
							a
						} else {
							b
						};
						let (ewi, _, c) = candidates.swap_remove(best);
						(ewi, c)
					},
					Some(key) => {
						// For weight=1, weight / -ln(u) is strictly increasing in u, so comparing the raw
						// hash chooses exactly the same endpoint while avoiding an f64 conversion and ln()
						// for every candidate. A whole candidate set uses one score representation.
						let unit_weights = endpoints().all(|ewi| ewi.capacity == 1);
						candidates
							.map(|(ewi, _, c)| {
								let score = if unit_weights {
									RendezvousScore::Unweighted(rendezvous_hash(key, ewi.endpoint_hash))
								} else {
									RendezvousScore::Weighted(weighted_rendezvous_score(
										key,
										ewi.endpoint_hash,
										ewi.capacity,
									))
								};
								(ewi, score, c)
							})
							.max_by(|x, y| x.1.total_cmp(y.1))
							.map(|(ewi, _, c)| (ewi, c))?
					},
				};
				Some((ewi.endpoint.clone(), ewi.info.clone(), c))
			})
		})
	}

	/// Visit every endpoint, returning the first `Some` produced by `f`. Active
	/// endpoints from all buckets are visited before any rejected endpoint, e.g.:
	///   active in bucket 0
	///   active in bucket 1
	///   rejected in bucket 0
	///   rejected in bucket 1
	///
	/// Each bucket is loaded separately, not as one atomic snapshot. If another
	/// thread moves or evicts an endpoint mid-iteration, we may see it twice or
	/// not at all — safe for "pick one and stop", unsafe for counting.
	pub fn find_endpoint<F, R>(&self, mut f: F) -> Option<R>
	where
		F: FnMut(&Arc<T>, &Arc<EndpointInfo>) -> Option<R>,
	{
		for active_phase in [true, false] {
			for bucket in self.buckets.iter() {
				let group = bucket.load_full();
				let map = if active_phase {
					&group.active
				} else {
					&group.rejected
				};
				for (_, ewi) in map {
					if let Some(r) = f(&ewi.endpoint, &ewi.info) {
						return Some(r);
					}
				}
			}
		}
		None
	}

	pub fn insert_key(&self, key: EndpointKey, ep: T, bucket: usize) {
		let endpoint = EndpointWithInfo::new(&key, ep);
		self.event(EndpointEvent::Add(key, endpoint, bucket))
	}
	pub fn remove(&self, key: EndpointKey) {
		self.event(EndpointEvent::Delete(key))
	}

	pub fn num_buckets(&self) -> usize {
		self.buckets.len()
	}

	/// Re-distribute every endpoint across buckets using `f`. Endpoints where `f` returns
	/// `None` are dropped (e.g. Strict mode mismatch). EndpointInfo (health, latency, ejection
	/// state) is preserved — same Arcs, just moved between buckets.
	///
	/// Bucket count stays the same. If the number of buckets needs to change (LB config change),
	/// rebuild the EndpointSet instead.
	pub fn rebucket<F>(&self, ranker: F)
	where
		F: Fn(&T) -> Option<usize>,
	{
		let _mu = self.action_mutex.lock();
		let n = self.buckets.len();

		let mut new_active: Vec<IndexMap<EndpointKey, EndpointWithInfo<T>>> =
			(0..n).map(|_| IndexMap::new()).collect();
		let mut new_rejected: Vec<IndexMap<EndpointKey, EndpointWithInfo<T>>> =
			(0..n).map(|_| IndexMap::new()).collect();

		for bucket in &self.buckets {
			let g = bucket.load_full();
			for (entries, into) in [
				(&g.active, &mut new_active),
				(&g.rejected, &mut new_rejected),
			] {
				for (key, ep) in entries {
					let Some(b) = ranker(ep.endpoint.as_ref()) else {
						continue;
					};
					if b >= n {
						continue;
					}
					into[b].insert(key.clone(), ep.clone());
				}
			}
		}

		for (i, (active, rejected)) in new_active.into_iter().zip(new_rejected).enumerate() {
			// Redistributed EWIs may have any capacity, so derive the sampler
			// from scratch — no trusted prior to incrementally update from.
			self.buckets[i].store(Arc::new(EndpointGroup::from_pools(active, rejected)));
		}
	}

	fn event(&self, item: EndpointEvent<T>) {
		let _mu = self.action_mutex.lock();

		match item {
			EndpointEvent::Add(key, ep, bucket) => {
				let Some(slot) = self.buckets.get(bucket) else {
					// TODO this currently cannot happen, but we could maybe get better
					// structural guarantees if we stored the lb settings along with the EndpointSet
					// so that an inserter will always be able to tell the bucket count
					trace!(
						"bucket {bucket} out of range (have {}), dropping endpoint {key}",
						self.buckets.len()
					);
					return;
				};
				let mut eps = Arc::unwrap_or_clone(slot.load_full());
				eps.add(key, ep);
				slot.store(Arc::new(eps));
			},
			EndpointEvent::Delete(key) => {
				let Some(bucket) = Self::find_bucket_atomic(self.buckets.as_slice(), &key) else {
					return;
				};
				let mut eps = Arc::unwrap_or_clone(bucket.load_full());
				eps.remove(&key);
				bucket.store(Arc::new(eps));
			},
		}
	}
	fn worker(
		mut eviction_events: futures::channel::mpsc::Receiver<EvictionEvent>,
		buckets: Vec<Atomic<EndpointGroup<T>>>,
		action_mutex: Arc<Mutex<()>>,
	) {
		tokio::task::spawn(async move {
			let mut uneviction_heap: BinaryHeap<UnevictEntry> = Default::default();
			let handle_eviction = |uneviction_heap: &mut BinaryHeap<UnevictEntry>| {
				let UnevictEntry(until, key, restore_health) =
					uneviction_heap.pop().expect("heap is empty");

				trace!(%key, "unevict");
				// Serialize against XDS add/delete and rebucket — without this, their load→store
				// can overwrite (or be overwritten by) this handler's mutation.
				let _mu = action_mutex.lock();
				let Some(bucket) = Self::find_bucket_atomic(buckets.as_slice(), &key) else {
					return;
				};
				let mut eps = Arc::unwrap_or_clone(bucket.load_full());
				eps.unevict(key, |ep| {
					// Uneviction timers are queued independently from endpoint config changes.
					// A rejected endpoint can be removed, re-added with the same key, and evicted
					// again before the first timer fires. In that case the heap still contains the
					// old timer, but the endpoint's current eviction deadline is different; keep
					// the endpoint rejected and let the current timer handle restoration.
					if ep.info.evicted_until.load().as_deref() != Some(&until) {
						return false;
					}
					ep.info.evicted_until.store(None);
					if let Some(h) = restore_health {
						// Health scoring assumes normalized values in [0.0, 1.0].
						ep.info.health.set(h.clamp(0.0, 1.0));
					}
					true
				});
				bucket.store(Arc::new(eps));
			};
			let handle_recv_evict = |uneviction_heap: &mut BinaryHeap<UnevictEntry>,
			                         item: EvictionEvent| {
				let EvictionEvent::Evict {
					key,
					until,
					restore_health,
				} = item;

				let _mu = action_mutex.lock();
				let Some(bucket) = Self::find_bucket_atomic(buckets.as_slice(), &key) else {
					return;
				};
				let mut eps = Arc::unwrap_or_clone(bucket.load_full());

				uneviction_heap.push(UnevictEntry(until, key.clone(), restore_health));
				eps.evict(key);
				bucket.store(Arc::new(eps));
			};
			loop {
				let evict_at = uneviction_heap.peek().map(|e| e.0);
				tokio::select! {
					_ = maybe_sleep_until(evict_at) => handle_eviction(&mut uneviction_heap),
					item = eviction_events.recv() => {
						let Ok(item) = item else { return };
						handle_recv_evict(&mut uneviction_heap, item)
					}
				}
			}
		});
	}
	pub fn evict(&self, key: EndpointKey, time: Instant) {
		let Some(bucket) = self.find_bucket(&key) else {
			return;
		};
		if let Some(cur) = bucket.active.get(&key) {
			let prev = cur
				.info
				.evicted_until
				.compare_and_swap(&None::<Arc<_>>, Some(Arc::new(time)));
			if prev.is_none() {
				self.eviction_worker.start();
				let mut tx = self.tx_eviction.clone();
				tokio::spawn(async move {
					let _ = tx
						.send(EvictionEvent::Evict {
							key,
							until: time,
							restore_health: None,
						})
						.await;
				});
			}
		}
	}
}

const ALPHA: f64 = 0.3;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EndpointInfo {
	/// health keeps track of the success rate for the endpoint.
	health: Ewma,
	/// request latency tracks the latency of requests
	request_latency: Ewma,
	/// pending_requests keeps track of the total number of pending requests.
	pending_requests: ActiveCounter,
	/// total_requests keeps track of the total number of requests.
	total_requests: AtomicU64,
	/// Number of consecutive unhealthy responses (reset to 0 on success).
	consecutive_failures: AtomicU64,
	/// Number of times this endpoint has been ejected. Used as a multiplier on
	/// the base ejection duration so repeatedly-failing hosts stay out longer.
	/// Reset to 0 when the endpoint handles a successful request.
	times_ejected: AtomicU64,
	#[serde(with = "serde_instant_option")]
	/// evicted_until is the time at which the endpoint will be evicted.
	evicted_until: AtomicOption<Instant>,
}

impl Default for EndpointInfo {
	fn default() -> Self {
		Self {
			health: Ewma::new(1.0),
			// TODO: this will overload them on the first request
			request_latency: Default::default(),
			pending_requests: Default::default(),
			total_requests: Default::default(),
			consecutive_failures: Default::default(),
			times_ejected: Default::default(),
			evicted_until: Arc::new(Default::default()),
		}
	}
}

impl EndpointInfo {
	pub fn new() -> Self {
		Self::default()
	}
	/// Current health score (0.0–1.0) for threshold-based eviction.
	pub fn health_score(&self) -> f64 {
		self.health.load()
	}
	pub fn consecutive_failures(&self) -> u64 {
		self.consecutive_failures.load(AtomicOrdering::Relaxed)
	}
	pub fn times_ejected(&self) -> u64 {
		self.times_ejected.load(AtomicOrdering::Relaxed)
	}
	// Todo: fine-tune the algorithm here
	pub fn score(&self) -> f64 {
		let latency_penalty =
			self.request_latency.load() * (1.0 + self.pending_requests.countf() * 0.1);
		self.health.load() / (1.0 + latency_penalty)
	}
	fn start_request(
		self: &Arc<Self>,
		key: Strng,
		tx_sender: futures::channel::mpsc::Sender<EvictionEvent>,
		eviction_starter: Arc<dyn EvictionStarter>,
	) -> ActiveHandle {
		self.total_requests.fetch_add(1, AtomicOrdering::Relaxed);
		ActiveHandle {
			info: self.clone(),
			key,
			tx: tx_sender,
			eviction_starter,
			counter: self.pending_requests.0.clone(),
		}
	}
}

#[derive(Debug, Default, Serialize)]
pub struct Ewma(atomic_float::AtomicF64);

impl Ewma {
	pub fn new(f: f64) -> Self {
		Ewma(atomic_float::AtomicF64::new(f))
	}
	pub fn load(&self) -> f64 {
		self.0.load(AtomicOrdering::Relaxed)
	}
	/// Set the value directly (e.g. when unevicting to give the endpoint a recovery score).
	pub fn set(&self, value: f64) {
		self.0.store(value, AtomicOrdering::Relaxed);
	}
	pub fn record(&self, nv: f64) {
		let _ = self
			.0
			.fetch_update(AtomicOrdering::SeqCst, AtomicOrdering::Relaxed, |old| {
				Some(if old == 0.0 {
					nv
				} else {
					ALPHA * nv + (1.0 - ALPHA) * old
				})
			});
	}
}

#[derive(Clone, Debug, Default)]
pub struct ActiveCounter(Arc<()>);

impl Serialize for ActiveCounter {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		self.count().serialize(serializer)
	}
}

#[derive(Clone, Debug)]
pub struct ActiveHandle {
	info: Arc<EndpointInfo>,
	key: Strng,
	tx: futures::channel::mpsc::Sender<EvictionEvent>,
	eviction_starter: Arc<dyn EvictionStarter>,
	#[allow(dead_code)]
	counter: Arc<()>,
}

impl ActiveHandle {
	/// Current endpoint health score (0.0–1.0) for eviction threshold checks.
	pub fn health_score(&self) -> f64 {
		self.info.health_score()
	}
	pub fn consecutive_failures(&self) -> u64 {
		self.info.consecutive_failures()
	}
	pub fn times_ejected(&self) -> u64 {
		self.info.times_ejected()
	}
	pub fn finish_request(
		self,
		success: bool,
		latency: Option<Duration>,
		eviction_time: Option<Duration>,
		restore_health: Option<f64>,
	) {
		if success {
			if let Some(latency) = latency {
				self.info.request_latency.record(latency.as_secs_f64());
			}
			self.info.health.record(1.0);
			self
				.info
				.consecutive_failures
				.store(0, AtomicOrdering::Relaxed);
			self.info.times_ejected.store(0, AtomicOrdering::Relaxed);
		} else {
			self.info.health.record(0.0);
			self
				.info
				.consecutive_failures
				.fetch_add(1, AtomicOrdering::Relaxed);
		};
		if let Some(eviction_time) = eviction_time {
			let time = Instant::now() + eviction_time;
			let prev = self
				.info
				.evicted_until
				.compare_and_swap(&None::<Arc<_>>, Some(Arc::new(time)));
			if prev.is_none() {
				// Only count an ejection when this request actually starts a new
				// eviction window. Failures of in-flight requests during an existing
				// window are no-ops here, so bumping the counter would inflate the
				// ejection-duration multiplier without extending the eviction.
				self
					.info
					.times_ejected
					.fetch_add(1, AtomicOrdering::Relaxed);
				self.eviction_starter.start();
				let mut tx = self.tx.clone();
				let key = self.key.clone();
				tokio::spawn(async move {
					let _ = tx
						.send(EvictionEvent::Evict {
							key,
							until: time,
							restore_health,
						})
						.await;
				});
			}
		}
	}
}

impl ActiveCounter {
	pub fn new(&self) -> ActiveCounter {
		Default::default()
	}
	/// Count returns the number of active instances.
	pub fn count(&self) -> usize {
		// We have a count, so ignore that one
		Arc::strong_count(&self.0) - 1
	}
	pub fn countf(&self) -> f64 {
		self.count() as f64
	}
}

async fn maybe_sleep_until(till: Option<Instant>) {
	if let Some(till) = till {
		sleep_until(till.into()).await;
	} else {
		pending::<()>().await;
	}
}

impl<T> serde::Serialize for EndpointSet<T>
where
	EndpointWithInfo<T>: Serialize,
	T: Serialize,
{
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: Serializer,
	{
		let mut seq = serializer.serialize_seq(Some(self.buckets.len()))?;
		for b in self.buckets.iter() {
			seq.serialize_element(&b.load_full())?;
		}
		seq.end()
	}
}

pub struct ActiveEndpointsIter<T>(Arc<EndpointGroup<T>>);
impl<T> ActiveEndpointsIter<T> {
	pub fn iter(&self) -> impl ExactSizeIterator<Item = (&Arc<T>, &Arc<EndpointInfo>)> {
		self.index().iter().map(|(_k, v)| (&v.endpoint, &v.info))
	}
	pub fn index(&self) -> &IndexMap<EndpointKey, EndpointWithInfo<T>> {
		if self.is_active_phase() {
			&self.0.active
		} else {
			// If we have no active endpoints, return the rejected ones
			&self.0.rejected
		}
	}
	pub fn is_active_phase(&self) -> bool {
		!self.0.active.is_empty()
	}
	/// The sampler for the active pool. `None` in the rejected-fallback phase,
	/// where capacity weighting doesn't apply.
	pub fn sampler(&self) -> Option<&Sampler> {
		self.is_active_phase().then_some(&self.0.sampler)
	}
}

#[cfg(feature = "internal_benches")]
mod benches {
	use divan::{Bencher, black_box};

	use super::*;

	fn affinity_fixture(
		endpoint_count: usize,
		capacity: impl Fn(usize) -> u32,
	) -> (EndpointSet<Endpoint>, store::DiscoveryStore) {
		let endpoints = EndpointSet::new_empty(1);
		let mut discovery = store::DiscoveryStore::new();
		let ranker = LocalityRanker::new(None, None);

		for i in 0..endpoint_count {
			let uid: Strng = format!("affinity-bench-{i:04}").into();
			let capacity = capacity(i);
			let workload = Arc::new(Workload {
				uid: uid.clone(),
				capacity,
				..Default::default()
			});
			discovery.workloads.insert(workload.clone());
			endpoints.insert(
				Endpoint {
					workload_uid: uid,
					port: HashMap::from([(80, 8080)]),
					status: crate::types::discovery::HealthStatus::Healthy,
				},
				&workload,
				&ranker,
			);
		}

		(endpoints, discovery)
	}

	/// Measures the common equal-weight path, which uses integer rendezvous scores and avoids
	/// computing a logarithm for each endpoint.
	#[divan::bench(args = [1_usize, 4, 16, 64, 256, 1024])]
	fn select_affinity_uniform(b: Bencher, endpoint_count: usize) {
		let (endpoints, discovery) = affinity_fixture(endpoint_count, |_| 1);
		let affinity_key = hash_affinity_key(b"affinity-benchmark-client");

		b.bench_local(|| {
			black_box(endpoints.select(Some(black_box(affinity_key)), |ewi, _| {
				let workload = viable(&discovery.workloads, 8080, 80, &ewi.endpoint)?;
				Some((ewi.info.score(), workload.clone()))
			}))
		});
	}

	/// Measures weighted affinity selection with capacities cycling through 1, 2, 3, and 4.
	#[divan::bench(args = [1_usize, 4, 16, 64, 256, 1024])]
	fn select_affinity_weighted(b: Bencher, endpoint_count: usize) {
		let (endpoints, discovery) = affinity_fixture(endpoint_count, |i| (i % 4 + 1) as u32);
		let affinity_key = hash_affinity_key(b"affinity-benchmark-client");

		b.bench_local(|| {
			black_box(endpoints.select(Some(black_box(affinity_key)), |ewi, _| {
				let workload = viable(&discovery.workloads, 8080, 80, &ewi.endpoint)?;
				Some((ewi.info.score(), workload.clone()))
			}))
		});
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn rendezvous_score_is_stable_and_respects_weight() {
		let affinity_key = hash_affinity_key(b"client-a");
		let endpoint_a = hash_endpoint_key(b"endpoint-a");
		let first = weighted_rendezvous_score(affinity_key, endpoint_a, 1);
		assert_eq!(
			first,
			weighted_rendezvous_score(affinity_key, endpoint_a, 1)
		);
		assert_eq!(
			first * 4.0,
			weighted_rendezvous_score(affinity_key, endpoint_a, 4)
		);
		assert_ne!(
			first,
			weighted_rendezvous_score(affinity_key, hash_endpoint_key(b"endpoint-b"), 1)
		);
	}

	// --- Ewma ---

	#[test]
	fn ewma_initial_value() {
		let ewma = Ewma::new(1.0);
		assert_eq!(ewma.load(), 1.0);
	}

	#[test]
	fn ewma_default_is_zero() {
		let ewma = Ewma::default();
		assert_eq!(ewma.load(), 0.0);
	}

	#[test]
	fn ewma_set_overwrites() {
		let ewma = Ewma::new(1.0);
		ewma.set(0.42);
		assert_eq!(ewma.load(), 0.42);
	}

	#[test]
	fn ewma_first_record_from_zero_sets_directly() {
		let ewma = Ewma::default(); // 0.0
		ewma.record(1.0);
		// When old==0.0, result is nv directly
		assert_eq!(ewma.load(), 1.0);
	}

	#[test]
	fn ewma_record_sequence_failures() {
		let ewma = Ewma::new(1.0);
		// ALPHA = 0.3, record(0.0) simulates a failure
		ewma.record(0.0); // 0.3*0 + 0.7*1.0 = 0.7
		assert!((ewma.load() - 0.7).abs() < 1e-10);
		ewma.record(0.0); // 0.3*0 + 0.7*0.7 = 0.49
		assert!((ewma.load() - 0.49).abs() < 1e-10);
		ewma.record(0.0); // 0.3*0 + 0.7*0.49 = 0.343
		assert!((ewma.load() - 0.343).abs() < 1e-10);
	}

	#[test]
	fn ewma_recovery_after_failures() {
		let ewma = Ewma::new(0.343);
		ewma.record(1.0); // 0.3*1.0 + 0.7*0.343 = 0.5401
		assert!((ewma.load() - 0.5401).abs() < 1e-10);
	}

	#[test]
	fn ewma_restore_health_full_reset() {
		let ewma = Ewma::new(1.0);
		// 3 failures: 1.0 → 0.7 → 0.49 → 0.343
		ewma.record(0.0);
		ewma.record(0.0);
		ewma.record(0.0);
		assert!((ewma.load() - 0.343).abs() < 1e-10);

		// Simulate uneviction with restoreHealth = 1.0
		ewma.set(1.0);
		assert_eq!(ewma.load(), 1.0);

		// Failures start fresh from 1.0
		ewma.record(0.0); // 0.7
		assert!((ewma.load() - 0.7).abs() < 1e-10);
		ewma.record(0.0); // 0.49
		assert!((ewma.load() - 0.49).abs() < 1e-10);
	}

	#[test]
	fn ewma_restore_health_zero() {
		let ewma = Ewma::new(1.0);
		ewma.record(0.0);
		ewma.record(0.0);
		ewma.record(0.0);

		// Simulate uneviction with restoreHealth = 0.0
		ewma.set(0.0);
		assert_eq!(ewma.load(), 0.0);

		// record(0.0) when old==0.0: result = nv = 0.0 (stays at zero)
		ewma.record(0.0);
		assert_eq!(ewma.load(), 0.0);
	}

	#[test]
	fn ewma_restore_health_partial() {
		let ewma = Ewma::new(1.0);
		ewma.record(0.0);
		ewma.record(0.0);
		ewma.record(0.0);

		// Simulate uneviction with restoreHealth = 0.5
		ewma.set(0.5);
		assert_eq!(ewma.load(), 0.5);

		// Next failure: 0.3*0 + 0.7*0.5 = 0.35
		ewma.record(0.0);
		assert!((ewma.load() - 0.35).abs() < 1e-10);
	}

	// --- EndpointInfo ---

	#[test]
	fn endpoint_info_default_health() {
		let info = EndpointInfo::default();
		assert_eq!(info.health_score(), 1.0);
		assert_eq!(info.consecutive_failures(), 0);
		assert_eq!(info.times_ejected(), 0);
	}

	#[test]
	fn mean_health_includes_all_active_service_endpoints() {
		let eps = EndpointSet::new(vec![vec![("pod1".into(), ()), ("pod2".into(), ())]]);
		eps
			.best_bucket()
			.active
			.get("pod1")
			.unwrap()
			.info
			.health
			.set(0.5);
		assert_eq!(eps.mean_health(), Some(0.75));
		assert_eq!(EndpointSet::<()>::new_empty(1).mean_health(), None);
	}

	// --- EndpointSet eviction integration ---

	#[tokio::test]
	async fn endpoint_set_eviction_and_uneviction() {
		tokio::time::pause();
		let key: Strng = "ep1".into();
		let eps = EndpointSet::new(vec![vec![(key.clone(), "backend1")]]);

		// Endpoint is initially in the active set
		let group = eps.best_bucket();
		assert!(group.active.contains_key(&key));
		assert!(!group.rejected.contains_key(&key));

		// Start a request and finish with eviction
		let info = group.active.get(&key).unwrap().info.clone();
		let handle = eps.start_request(key.clone(), &info);
		handle.finish_request(
			false,
			Some(Duration::from_millis(10)),
			Some(Duration::from_millis(100)),
			Some(1.0),
		);

		yield_until(|| eps.best_bucket().rejected.contains_key(&key))
			.await
			.expect("endpoint should be evicted");

		tokio::time::advance(Duration::from_millis(150)).await;
		yield_until(|| eps.best_bucket().active.contains_key(&key))
			.await
			.expect("endpoint should be unevicted");

		// Endpoint should be back in active with health reset to 1.0
		let group = eps.best_bucket();
		let ep_info = &group.active.get(&key).unwrap().info;
		assert_eq!(ep_info.health_score(), 1.0, "health should be reset to 1.0");
	}

	#[tokio::test]
	async fn endpoint_set_repeated_failure_during_window_does_not_bump_times_ejected() {
		let key: Strng = "ep1".into();
		let eps = EndpointSet::new(vec![vec![(key.clone(), "backend1")]]);

		let info = eps.best_bucket().active.get(&key).unwrap().info.clone();

		// First failure starts a 100ms eviction window.
		eps.start_request(key.clone(), &info).finish_request(
			false,
			Some(Duration::from_millis(10)),
			Some(Duration::from_millis(100)),
			Some(1.0),
		);
		assert_eq!(info.times_ejected(), 1);

		// A second failure while still inside the window must not bump the counter:
		// the eviction CAS no-ops, so counting it would inflate the multiplier.
		eps.start_request(key.clone(), &info).finish_request(
			false,
			Some(Duration::from_millis(10)),
			Some(Duration::from_millis(100)),
			Some(1.0),
		);
		assert_eq!(
			info.times_ejected(),
			1,
			"repeated failure during eviction window should not bump times_ejected"
		);
	}

	#[tokio::test]
	async fn endpoint_set_uneviction_restore_health_zero() {
		tokio::time::pause();
		let key: Strng = "ep1".into();
		let eps = EndpointSet::new(vec![vec![(key.clone(), "backend1")]]);

		let group = eps.best_bucket();
		let info = group.active.get(&key).unwrap().info.clone();
		let handle = eps.start_request(key.clone(), &info);
		handle.finish_request(
			false,
			Some(Duration::from_millis(10)),
			Some(Duration::from_millis(100)),
			Some(0.0),
		);

		yield_until(|| eps.best_bucket().rejected.contains_key(&key))
			.await
			.expect("endpoint should be evicted");
		tokio::time::advance(Duration::from_millis(150)).await;
		yield_until(|| eps.best_bucket().active.contains_key(&key))
			.await
			.expect("endpoint should be unevicted");

		let group = eps.best_bucket();
		let ep_info = &group.active.get(&key).unwrap().info;
		assert_eq!(
			ep_info.health_score(),
			0.0,
			"health should be set to 0.0 on uneviction"
		);
	}

	#[tokio::test]
	async fn endpoint_set_uneviction_no_restore_health() {
		tokio::time::pause();
		let key: Strng = "ep1".into();
		let eps = EndpointSet::new(vec![vec![(key.clone(), "backend1")]]);

		let group = eps.best_bucket();
		let info = group.active.get(&key).unwrap().info.clone();

		// Record a failure to lower health before eviction
		info.health.record(0.0); // 0.3*0 + 0.7*1.0 = 0.7

		let handle = eps.start_request(key.clone(), &info);
		handle.finish_request(
			false,
			Some(Duration::from_millis(10)),
			Some(Duration::from_millis(100)),
			None,
		);

		yield_until(|| eps.best_bucket().rejected.contains_key(&key))
			.await
			.expect("endpoint should be evicted");
		tokio::time::advance(Duration::from_millis(150)).await;
		yield_until(|| eps.best_bucket().active.contains_key(&key))
			.await
			.expect("endpoint should be unevicted");

		let group = eps.best_bucket();
		let ep_info = &group.active.get(&key).unwrap().info;
		// Health was recorded as 0.0 in finish_request (failure),
		// starting from 0.7: 0.3*0 + 0.7*0.7 = 0.49
		assert!(
			(ep_info.health_score() - 0.49).abs() < 1e-10,
			"health should be unchanged from pre-eviction EWMA, got {}",
			ep_info.health_score()
		);
	}

	#[tokio::test]
	async fn stale_unevict_timer_does_not_restore_readded_endpoint() {
		tokio::time::pause();
		let key: Strng = "ep1".into();
		let eps = EndpointSet::new(vec![vec![(key.clone(), "backend1")]]);

		eps.evict(key.clone(), Instant::now() + Duration::from_millis(50));
		yield_until(|| eps.best_bucket().rejected.contains_key(&key))
			.await
			.expect("first endpoint should be evicted");

		eps.remove(key.clone());
		eps.insert_key(key.clone(), "backend2", 0);
		eps.evict(key.clone(), Instant::now() + Duration::from_millis(200));
		yield_until(|| eps.best_bucket().rejected.contains_key(&key))
			.await
			.expect("re-added endpoint should be evicted");

		tokio::time::advance(Duration::from_millis(100)).await;
		tokio::task::yield_now().await;
		let group = eps.best_bucket();
		assert!(
			group.rejected.contains_key(&key),
			"old unevict timer must not restore the re-added endpoint early"
		);

		tokio::time::advance(Duration::from_millis(150)).await;
		yield_until(|| eps.best_bucket().active.contains_key(&key))
			.await
			.expect("current unevict timer should eventually restore the endpoint");
		let group = eps.best_bucket();
		assert_eq!(*group.active.get(&key).unwrap().endpoint, "backend2");
	}

	#[test]
	fn endpoint_set_is_empty() {
		assert!(EndpointSet::<&str>::new_empty(1).is_empty());
		assert!(EndpointSet::<&str>::new_empty(3).is_empty());
		assert!(EndpointSet::<&str>::new(vec![]).is_empty());

		let eps = EndpointSet::new(vec![vec![(strng::new("ep1"), "backend1")]]);
		assert!(!eps.is_empty());

		// An endpoint in a lower priority bucket still makes the set non-empty.
		let eps = EndpointSet::<&str>::new_empty(3);
		eps.insert_key(strng::new("ep1"), "backend1", 2);
		assert!(!eps.is_empty());
	}

	#[test]
	fn endpoint_set_is_empty_transitions() {
		let eps = EndpointSet::<&str>::new_empty(2);
		assert!(eps.is_empty());
		eps.insert_key(strng::new("ep1"), "backend1", 1);
		assert!(!eps.is_empty());
		eps.insert_key(strng::new("ep2"), "backend2", 0);
		eps.remove(strng::new("ep1"));
		assert!(!eps.is_empty());
		eps.remove(strng::new("ep2"));
		assert!(eps.is_empty());
	}

	#[tokio::test]
	async fn endpoint_set_with_only_rejected_endpoint_is_not_empty() {
		tokio::time::pause();
		let key: Strng = "ep1".into();
		let eps = EndpointSet::new(vec![vec![(key.clone(), "backend1")]]);

		eps.evict(key.clone(), Instant::now() + Duration::from_secs(60));
		yield_until(|| eps.best_bucket().rejected.contains_key(&key))
			.await
			.expect("endpoint should be evicted");
		let group = eps.best_bucket();
		assert!(group.active.is_empty());
		assert!(!group.rejected.is_empty());
		assert!(
			!eps.is_empty(),
			"an outlier-ejected endpoint must not count as scaled to zero"
		);

		// Removing the ejected endpoint makes the set empty.
		eps.remove(key.clone());
		assert!(eps.is_empty());
	}

	#[test]
	fn endpoint_set_is_not_empty_during_rebucket() {
		let eps = EndpointSet::<&'static str>::new_empty(2);
		install(&eps, 0, build_group(&["a"], &[]));

		// Replay rebucket moving "a" from bucket 0 to bucket 1, paused between the two stores.
		let moved = eps.buckets[0].load_full();
		let mu = eps.action_mutex.lock();
		eps.buckets[0].store(Arc::new(EndpointGroup::default()));
		// The lock-free scan sees the gap, so `is_empty` must not trust it alone.
		assert!(!eps.any(|_| true));
		let started = std::sync::Barrier::new(3);
		std::thread::scope(|s| {
			let confirm_reader = s.spawn(|| {
				started.wait();
				!eps.confirm_matching(|_| true)
			});
			let public_reader = s.spawn(|| {
				started.wait();
				eps.is_empty()
			});
			// Both checks need the lock, which is held until the move completes, so neither may
			// return early while the endpoint is between buckets.
			started.wait();
			std::thread::sleep(Duration::from_millis(20));
			assert!(
				!confirm_reader.is_finished(),
				"confirm_matching must wait for the lock"
			);
			assert!(
				!public_reader.is_finished(),
				"is_empty must wait for confirm_matching while buckets are moving"
			);
			eps.buckets[1].store(moved);
			drop(mu);
			assert!(!confirm_reader.join().unwrap());
			assert!(!public_reader.join().unwrap());
		});
		assert!(!eps.is_empty());
	}

	#[test]
	fn endpoint_set_has_endpoint_for_port_respects_named_ports_and_rebucket() {
		let eps = EndpointSet::<Endpoint>::new_empty(2);
		let ep_port_80 = Endpoint {
			workload_uid: "ep-80".into(),
			port: HashMap::from([(80, 8080)]),
			status: crate::types::discovery::HealthStatus::Healthy,
		};
		eps.insert_key(strng::new("ep-80"), ep_port_80, 0);

		// Named target port (0) requires an explicit per-endpoint mapping for the requested port.
		assert!(eps.has_endpoint_for_port(80, 0));
		assert!(!eps.has_endpoint_for_port(90, 0));
		// Numeric target port accepts any endpoint in the set.
		assert!(eps.has_endpoint_for_port(90, 9090));

		// Replay rebucket moving the port-80 endpoint from bucket 0 to bucket 1, paused mid-move.
		let moved = eps.buckets[0].load_full();
		let mu = eps.action_mutex.lock();
		eps.buckets[0].store(Arc::new(EndpointGroup::default()));
		assert!(!eps.any(|ep| ep.port.contains_key(&80)));
		let started = std::sync::Barrier::new(2);
		std::thread::scope(|s| {
			let reader = s.spawn(|| {
				started.wait();
				eps.has_endpoint_for_port(80, 0)
			});
			started.wait();
			std::thread::sleep(Duration::from_millis(20));
			assert!(
				!reader.is_finished(),
				"has_endpoint_for_port must wait for the lock while buckets are moving"
			);
			eps.buckets[1].store(moved);
			drop(mu);
			assert!(reader.join().unwrap());
		});

		// Adding an endpoint with a mapping for port 90 makes named port 90 ready too.
		let ep_port_90 = Endpoint {
			workload_uid: "ep-90".into(),
			port: HashMap::from([(90, 9090)]),
			status: crate::types::discovery::HealthStatus::Healthy,
		};
		eps.insert_key(strng::new("ep-90"), ep_port_90, 1);
		assert!(eps.has_endpoint_for_port(90, 0));
	}

	#[test]
	fn select_endpoint_override_honors_numeric_service_target_port_fallback() {
		let ip: std::net::IpAddr = "10.0.0.1".parse().unwrap();
		let mut discovery = store::DiscoveryStore::new();
		let wl = Arc::new(Workload {
			uid: "ep-1".into(),
			name: "ep-1".into(),
			workload_ips: vec![ip],
			..Default::default()
		});
		discovery.workloads.insert(wl.clone());
		let workloads = &discovery.workloads;

		let build_svc = |svc_target_port: u16, ep_ports: HashMap<u16, u16>| {
			let svc = Service {
				name: "svc".into(),
				namespace: "ns".into(),
				hostname: "svc.ns.svc.cluster.local".into(),
				ports: HashMap::from([(80, svc_target_port)]),
				..Default::default()
			};
			let ep = Endpoint {
				workload_uid: wl.uid.clone(),
				port: ep_ports,
				status: crate::types::discovery::HealthStatus::Healthy,
			};
			svc.endpoints.insert_key(wl.uid.clone(), ep, 0);
			svc
		};

		// Empty per-endpoint port map falls back to numeric Service target_port.
		let svc_numeric = build_svc(8080, HashMap::new());
		let selected = svc_numeric.endpoints.select_endpoint(
			workloads,
			&svc_numeric,
			80,
			Some(SocketAddr::new(ip, 8080)),
		);
		assert_eq!(
			selected.map(|(ep, _, _)| ep.workload_uid.clone()),
			Some(wl.uid.clone())
		);

		// Empty per-endpoint port map rejects a mismatched port.
		assert!(
			svc_numeric
				.endpoints
				.select_endpoint(workloads, &svc_numeric, 80, Some(SocketAddr::new(ip, 9999)))
				.is_none()
		);

		// Explicit per-endpoint override for svc_port suppresses the Service fallback port,
		// while still accepting the explicit override port.
		let svc_override = build_svc(8080, HashMap::from([(80, 9090)]));
		assert!(
			svc_override
				.endpoints
				.select_endpoint(
					workloads,
					&svc_override,
					80,
					Some(SocketAddr::new(ip, 8080))
				)
				.is_none()
		);
		let selected = svc_override.endpoints.select_endpoint(
			workloads,
			&svc_override,
			80,
			Some(SocketAddr::new(ip, 9090)),
		);
		assert_eq!(
			selected.map(|(ep, _, _)| ep.workload_uid.clone()),
			Some(wl.uid.clone())
		);

		// Named Service target_port (0) never matches when the endpoint has no port mapping.
		let svc_named = build_svc(0, HashMap::new());
		assert!(
			svc_named
				.endpoints
				.select_endpoint(workloads, &svc_named, 80, Some(SocketAddr::new(ip, 80)))
				.is_none()
		);
		assert!(
			svc_named
				.endpoints
				.select_endpoint(workloads, &svc_named, 80, Some(SocketAddr::new(ip, 0)))
				.is_none()
		);
	}

	async fn yield_until(mut f: impl FnMut() -> bool) -> Result<(), ()> {
		for _ in 0..100 {
			if f() {
				return Ok(());
			}
			tokio::task::yield_now().await;
		}
		Err(())
	}

	#[test]
	fn consecutive_failures_increments_on_failure() {
		let info = EndpointInfo::default();
		assert_eq!(info.consecutive_failures(), 0);

		info
			.consecutive_failures
			.fetch_add(1, AtomicOrdering::Relaxed);
		assert_eq!(info.consecutive_failures(), 1);

		info
			.consecutive_failures
			.fetch_add(1, AtomicOrdering::Relaxed);
		assert_eq!(info.consecutive_failures(), 2);
	}

	#[test]
	fn consecutive_failures_not_reset_by_uneviction() {
		let info = EndpointInfo::default();
		// Simulate 3 failures
		info.consecutive_failures.store(3, AtomicOrdering::Relaxed);
		// Simulate what uneviction does: only resets health, not consecutive_failures
		info.health.set(1.0);
		assert_eq!(
			info.consecutive_failures(),
			3,
			"consecutive_failures should NOT be reset on uneviction"
		);
	}

	// --- AllEndpointsIter ---

	fn build_group(
		active: &[&'static str],
		rejected: &[&'static str],
	) -> EndpointGroup<&'static str> {
		let active_map = active
			.iter()
			.map(|v| {
				let key = (*v).into();
				let endpoint = EndpointWithInfo::new(&key, *v);
				(key, endpoint)
			})
			.collect();
		let rejected_map = rejected
			.iter()
			.map(|v| {
				let key = (*v).into();
				let endpoint = EndpointWithInfo::new(&key, *v);
				(key, endpoint)
			})
			.collect();
		EndpointGroup::from_pools(active_map, rejected_map)
	}

	fn install(eps: &EndpointSet<&'static str>, idx: usize, g: EndpointGroup<&'static str>) {
		eps.buckets[idx].store(Arc::new(g));
	}

	fn collect_values(eps: &EndpointSet<&'static str>) -> Vec<&'static str> {
		let mut out = Vec::new();
		eps.find_endpoint(|ep, _| -> Option<()> {
			out.push(**ep);
			None
		});
		out
	}

	#[tokio::test]
	async fn all_endpoints_empty() {
		let eps = EndpointSet::<&'static str>::new_empty(2);
		assert!(collect_values(&eps).is_empty());
	}

	#[tokio::test]
	async fn all_endpoints_active_before_rejected_across_buckets() {
		let eps = EndpointSet::<&'static str>::new_empty(2);
		install(&eps, 0, build_group(&["a0"], &["r0"]));
		install(&eps, 1, build_group(&["a1"], &["r1"]));
		// All actives across buckets first, then all rejecteds.
		assert_eq!(collect_values(&eps), vec!["a0", "a1", "r0", "r1"]);
	}

	#[tokio::test]
	async fn all_endpoints_skips_empty_buckets_and_phases() {
		let eps = EndpointSet::<&'static str>::new_empty(3);
		install(&eps, 0, build_group(&["a0"], &[]));
		// bucket 1 left empty
		install(&eps, 2, build_group(&[], &["r2"]));
		assert_eq!(collect_values(&eps), vec!["a0", "r2"]);
	}

	// --- rebucket ---

	#[tokio::test]
	async fn rebucket_moves_endpoints_between_buckets() {
		// Start with endpoints "a" and "b" both in bucket 0.
		let eps = EndpointSet::<&'static str>::new_empty(2);
		install(&eps, 0, build_group(&["a", "b"], &[]));

		// Rebucket: send "a" to bucket 1, keep "b" in bucket 0.
		eps.rebucket(|endpoint| Some(if *endpoint == "a" { 1 } else { 0 }));

		let bucket_0 = eps.buckets[0].load_full();
		let bucket_1 = eps.buckets[1].load_full();

		assert_eq!(bucket_0.active.len(), 1, "bucket 0 should only contain b");
		assert!(bucket_0.active.contains_key(&Strng::from("b")));

		assert_eq!(bucket_1.active.len(), 1, "bucket 1 should only contain a");
		assert!(bucket_1.active.contains_key(&Strng::from("a")));
	}

	#[tokio::test]
	async fn rebucket_drops_none_and_out_of_range() {
		let eps = EndpointSet::<&'static str>::new_empty(2);
		install(&eps, 0, build_group(&["keep", "drop", "out_of_range"], &[]));

		eps.rebucket(|endpoint| match *endpoint {
			"keep" => Some(0),
			"drop" => None,
			// Callers should size buckets correctly; this guards against crashing
			// if an out-of-range index sneaks through.
			"out_of_range" => Some(99),
			_ => None,
		});

		assert_eq!(eps.buckets[0].load_full().active.len(), 1);
		assert_eq!(eps.buckets[1].load_full().active.len(), 0);
	}

	#[tokio::test]
	async fn rebucket_preserves_active_rejected_split() {
		let eps = EndpointSet::<&'static str>::new_empty(2);
		install(&eps, 0, build_group(&["a"], &["r"]));

		// Move everything to bucket 1.
		eps.rebucket(|_| Some(1));

		let bucket_0 = eps.buckets[0].load_full();
		let bucket_1 = eps.buckets[1].load_full();

		assert!(
			bucket_1.active.contains_key(&Strng::from("a")),
			"active stays active"
		);
		assert!(
			bucket_1.rejected.contains_key(&Strng::from("r")),
			"rejected stays rejected"
		);
		assert_eq!(bucket_0.active.len(), 0);
		assert_eq!(bucket_0.rejected.len(), 0);
	}

	#[tokio::test]
	async fn rebucket_preserves_endpoint_info_arc() {
		// Health/eviction state lives in EndpointInfo; rebucket must share the
		// same Arc rather than cloning the value.
		let eps = EndpointSet::<&'static str>::new_empty(2);
		install(&eps, 0, build_group(&["a"], &[]));

		let key = Strng::from("a");
		let info_before = Arc::as_ptr(&eps.buckets[0].load_full().active.get(&key).unwrap().info);

		eps.rebucket(|_| Some(1));

		let info_after = Arc::as_ptr(&eps.buckets[1].load_full().active.get(&key).unwrap().info);
		assert_eq!(info_before, info_after);
	}

	// --- LocalityRanker ---

	use crate::types::discovery::{
		LoadBalancer, LoadBalancerHealthPolicy, LoadBalancerMode, LoadBalancerScopes, Locality,
	};

	fn wl(network: &str, region: &str, zone: &str, node: &str, cluster: &str) -> Workload {
		Workload {
			network: network.into(),
			locality: Locality {
				region: region.into(),
				zone: zone.into(),
				subzone: "".into(),
			},
			node: node.into(),
			cluster_id: cluster.into(),
			..Default::default()
		}
	}

	fn lb(mode: LoadBalancerMode, prefs: Vec<LoadBalancerScopes>) -> LoadBalancer {
		LoadBalancer {
			routing_preferences: prefs,
			mode,
			health_policy: LoadBalancerHealthPolicy::default(),
		}
	}

	#[test]
	fn ranker_no_source_always_bucket_zero() {
		for mode in [
			LoadBalancerMode::Failover,
			LoadBalancerMode::Strict,
			LoadBalancerMode::Standard,
			LoadBalancerMode::Passthrough,
		] {
			let lbc = lb(mode, vec![LoadBalancerScopes::Zone]);
			let r = LocalityRanker::new(Some(&lbc), None);
			assert_eq!(r.bucket_for(&wl("n1", "r1", "z1", "_", "_")), Some(0));
		}
	}

	#[test]
	fn ranker_standard_and_passthrough_ignore_preferences() {
		// the control plane should not send preferences along with this mode, this is a defensive
		// check to ensure we ignore them if we do receive them in a non-bucketing mode
		let src = wl("n1", "r1", "z1", "_", "_");
		for mode in [LoadBalancerMode::Standard, LoadBalancerMode::Passthrough] {
			let lbc = lb(mode.clone(), vec![LoadBalancerScopes::Zone]);
			let r = LocalityRanker::new(Some(&lbc), Some(&src));
			assert_eq!(r.priority_levels(), 1, "mode {mode:?}");
			assert_eq!(
				r.bucket_for(&wl("n1", "r1", "z1", "_", "_")),
				Some(0),
				"mode {mode:?} matching endpoint"
			);
			assert_eq!(
				r.bucket_for(&wl("n1", "r1", "z9", "_", "_")),
				Some(0),
				"mode {mode:?} non-matching endpoint"
			);
		}
	}

	#[test]
	fn ranker_prefix_match_counts() {
		let src = wl("n1", "r1", "z1", "node1", "c1");
		let lbc = lb(
			LoadBalancerMode::Failover,
			vec![
				LoadBalancerScopes::Network,
				LoadBalancerScopes::Region,
				LoadBalancerScopes::Zone,
			],
		);
		let r = LocalityRanker::new(Some(&lbc), Some(&src));
		// full match -> 3
		assert_eq!(r.rank(&wl("n1", "r1", "z1", "_", "_")), Some(3));
		// miss on zone -> 2
		assert_eq!(r.rank(&wl("n1", "r1", "z2", "_", "_")), Some(2));
		// miss on region breaks the chain before zone is evaluated
		assert_eq!(r.rank(&wl("n1", "r2", "z1", "_", "_")), Some(1));
		// miss on first preference -> 0
		assert_eq!(r.rank(&wl("n2", "r1", "z1", "_", "_")), Some(0));
	}

	#[test]
	fn ranker_strict_drops_sub_full_match() {
		let src = wl("n1", "r1", "z1", "_", "_");
		let lbc = lb(
			LoadBalancerMode::Strict,
			vec![LoadBalancerScopes::Network, LoadBalancerScopes::Zone],
		);
		let r = LocalityRanker::new(Some(&lbc), Some(&src));
		assert_eq!(r.rank(&wl("n1", "_", "z1", "_", "_")), Some(2));
		assert_eq!(r.rank(&wl("n1", "_", "z2", "_", "_")), None);
		assert_eq!(r.rank(&wl("n2", "_", "z1", "_", "_")), None);
	}

	// --- Sampler / capacity weighting ---

	fn make_active(caps: &[u32]) -> IndexMap<EndpointKey, EndpointWithInfo<()>> {
		let mut map = IndexMap::new();
		for (i, &cap) in caps.iter().enumerate() {
			let key: Strng = format!("ep{i}").into();
			let endpoint = EndpointWithInfo::with_capacity(&key, (), cap);
			map.insert(key, endpoint);
		}
		map
	}

	fn add_with_capacity(group: &mut EndpointGroup<()>, key: &'static str, capacity: u32) {
		let key = key.into();
		let endpoint = EndpointWithInfo::with_capacity(&key, (), capacity);
		group.add(key, endpoint);
	}

	#[test]
	fn sampler_empty_map_is_uniform() {
		// Vacuously uniform; the empty-len check in callers prevents sampling.
		let active = make_active(&[]);
		assert!(matches!(build_sampler(&active), Sampler::Uniform));
	}

	#[test]
	fn sampler_all_default_capacity_is_uniform() {
		let active = make_active(&[1, 1, 1, 1]);
		assert!(matches!(build_sampler(&active), Sampler::Uniform));
	}

	#[test]
	fn sampler_all_equal_nonone_is_weighted() {
		// Uniform fast path only fires for the default cap=1. All-equal non-1
		// caps fall through to Weighted — correct, just not optimized.
		let active = make_active(&[5, 5, 5]);
		assert!(matches!(build_sampler(&active), Sampler::Weighted(_)));
	}

	#[test]
	fn sampler_all_zero_is_drained() {
		let active = make_active(&[0, 0, 0]);
		assert!(matches!(build_sampler(&active), Sampler::Drained));
		assert!(build_sampler(&active).is_drained());
	}

	#[test]
	fn sampler_single_zero_is_drained() {
		let active = make_active(&[0]);
		assert!(matches!(build_sampler(&active), Sampler::Drained));
	}

	#[test]
	fn sampler_weighted_3_1_distribution() {
		let active = make_active(&[3, 1]);
		let sampler = build_sampler(&active);
		let Sampler::Weighted(dist) = &sampler else {
			panic!("expected Weighted, got {sampler:?}");
		};
		assert_eq!(dist.weights().collect::<Vec<_>>(), vec![3u64, 1]);

		let mut rng = rand::rng();
		let mut counts = [0u32; 2];
		let n = 100_000u32;
		for _ in 0..n {
			let idx = dist.sample(&mut rng);
			counts[idx] += 1;
		}
		// Expect ~75/25; ±2% is comfortable for n=100k.
		let ratio0 = counts[0] as f64 / n as f64;
		assert!(
			(ratio0 - 0.75).abs() < 0.02,
			"index 0 share = {ratio0} (counts={counts:?})"
		);
	}

	#[test]
	fn sampler_zero_cap_endpoint_is_never_sampled() {
		// Mixed 0 and nonzero — the 0-cap index must never be returned.
		let active = make_active(&[0, 1, 1]);
		let sampler = build_sampler(&active);
		let Sampler::Weighted(dist) = &sampler else {
			panic!("expected Weighted, got {sampler:?}");
		};
		let mut rng = rand::rng();
		for _ in 0..1_000 {
			assert_ne!(
				dist.sample(&mut rng),
				0,
				"cap=0 endpoint must never be sampled"
			);
		}
	}

	#[test]
	fn build_sampler_reflects_active_state() {
		let mut group = EndpointGroup::<()>::default();
		add_with_capacity(&mut group, "a", 1);
		add_with_capacity(&mut group, "b", 1);
		assert!(matches!(group.sampler, Sampler::Uniform));

		// Replace "a" with cap=3 — now mixed, should become Weighted.
		add_with_capacity(&mut group, "a", 3);
		let Sampler::Weighted(dist) = &group.sampler else {
			panic!("expected Weighted, got {:?}", group.sampler);
		};
		assert_eq!(dist.weights().collect::<Vec<_>>(), vec![3u64, 1]);

		// Drain everything — should become Drained.
		add_with_capacity(&mut group, "a", 0);
		add_with_capacity(&mut group, "b", 0);
		assert!(group.sampler.is_drained());
	}

	#[test]
	fn update_sampler_preserves_uniform_when_cap_matches() {
		// Common XDS case: all endpoints share the default cap=1. Adds and
		// deletes should leave the sampler as Uniform.
		let mut group = EndpointGroup::<()>::default();
		add_with_capacity(&mut group, "a", 1);
		assert!(matches!(group.sampler, Sampler::Uniform));

		add_with_capacity(&mut group, "b", 1);
		assert!(matches!(group.sampler, Sampler::Uniform));

		group.remove(&Strng::from("b"));
		assert!(matches!(group.sampler, Sampler::Uniform));
	}

	#[test]
	fn update_sampler_rebuilds_on_cap_mismatch() {
		// Adding a cap=2 endpoint to a Uniform group must transition to Weighted.
		let mut group = EndpointGroup::<()>::default();
		add_with_capacity(&mut group, "a", 1);
		assert!(matches!(group.sampler, Sampler::Uniform));

		add_with_capacity(&mut group, "b", 2);
		assert!(matches!(group.sampler, Sampler::Weighted(_)));
	}

	#[test]
	fn update_sampler_drained_stays_drained_on_zero_cap_add() {
		let mut group = EndpointGroup::<()>::default();
		add_with_capacity(&mut group, "a", 0);
		assert!(matches!(group.sampler, Sampler::Drained));

		add_with_capacity(&mut group, "b", 0);
		assert!(matches!(group.sampler, Sampler::Drained));
	}

	#[test]
	fn update_sampler_remove_last_uniform_stays_uniform() {
		// Deleting the last active entry leaves the sampler as Uniform
		let mut group = EndpointGroup::<()>::default();
		add_with_capacity(&mut group, "a", 1);

		group.remove(&Strng::from("a"));
		assert!(matches!(group.sampler, Sampler::Uniform));
		assert!(!group.sampler.is_drained());
	}

	#[test]
	fn update_sampler_drops_drained_state_when_active_becomes_empty() {
		// Setup: one cap=0 endpoint → sampler is Drained.
		// Action: remove that endpoint.
		// Expect: sampler must NOT stay Drained. A drained sampler tells
		// select to skip the whole bucket, which would also skip
		// the rejected pool — the wrong behavior when active is empty.
		let mut group = EndpointGroup::<()>::default();
		add_with_capacity(&mut group, "a", 0);
		assert!(matches!(group.sampler, Sampler::Drained));

		group.remove(&Strng::from("a"));
		assert!(
			!group.sampler.is_drained(),
			"sampler stayed drained after removing the last cap=0 endpoint; \
			 select would now skip this bucket's rejected pool"
		);
	}

	#[test]
	fn ranker_node_and_cluster_scopes() {
		let src = wl("_", "_", "_", "nodeA", "clusterA");
		let lbc = lb(
			LoadBalancerMode::Failover,
			vec![LoadBalancerScopes::Cluster, LoadBalancerScopes::Node],
		);
		let r = LocalityRanker::new(Some(&lbc), Some(&src));
		assert_eq!(r.rank(&wl("_", "_", "_", "nodeA", "clusterA")), Some(2));
		assert_eq!(r.rank(&wl("_", "_", "_", "nodeB", "clusterA")), Some(1));
		assert_eq!(r.rank(&wl("_", "_", "_", "nodeA", "clusterB")), Some(0));
	}
}
