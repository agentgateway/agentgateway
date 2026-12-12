//! Shared test harness and helpers for service activation test suites.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::time::Duration;

use ::http::{Method, StatusCode};
use agent_core::strng;
use hyper_util::client::legacy::Client;
use tokio::io::AsyncReadExt;
use wiremock::MockServer;

use super::*;
use crate::http::Body;
use crate::store::{DiscoveryPreviousState, LocalWorkload};
use crate::telemetry::metrics::BackendLabels;
use crate::test_helpers::proxymock::*;
use crate::types::agent::{
	BackendReference, BackendTarget, BackendTrafficPolicy, PolicyTarget, PolicyType,
	SimpleBackendReference, TargetedPolicy,
};
use crate::types::discovery::{
	LoadBalancer, LoadBalancerHealthPolicy, LoadBalancerMode, NamespacedHostname, Service, Workload,
};

#[path = "activation_access_test.rs"]
mod access_tests;
#[path = "activation_contention_test.rs"]
mod contention_tests;
#[path = "activation_test.rs"]
mod core_tests;
#[path = "activation_grpc_test.rs"]
mod grpc_tests;
#[path = "activation_handoff_test.rs"]
mod handoff_tests;

const NAMESPACE: &str = "apps";
const HOSTNAME: &str = "checkout.apps.svc.cluster.local";
const PORT: u16 = 80;
const BACKEND: &str = "checkout.apps.svc.cluster.local:80";

const ALL_OUTCOMES: [ActivationOutcome; 7] = [
	ActivationOutcome::Dispatched,
	ActivationOutcome::MaxWait,
	ActivationOutcome::RequestDeadline,
	ActivationOutcome::Cancelled,
	ActivationOutcome::Overloaded,
	ActivationOutcome::ServiceRemoved,
	ActivationOutcome::Draining,
];

fn service_key() -> NamespacedHostname {
	NamespacedHostname {
		namespace: NAMESPACE.into(),
		hostname: HOSTNAME.into(),
	}
}

fn policy(max_wait: Duration, max_pending_requests: u32) -> Policy {
	Policy {
		max_wait,
		max_pending_requests: NonZeroU32::new(max_pending_requests).unwrap(),
	}
}

/// Test convenience wrapper around `resolve_service` for an eligible Service with `policy`.
async fn hold_for_endpoints(
	inputs: &ProxyInputs,
	policy: &Policy,
	svc: &Arc<Service>,
	port: u16,
	request_deadline: Option<std::time::Instant>,
) -> Result<(Arc<Service>, GaugeGuard), ProxyError> {
	let policies = BackendPolicies {
		activation: Some(*policy),
		..Default::default()
	};
	let (svc, guard) = super::resolve_service(
		inputs,
		&policies,
		HoldEligibility::Eligible,
		svc,
		port,
		request_deadline,
	)
	.await?;
	Ok((
		svc,
		guard.expect("eligible activation policy must return a demand guard"),
	))
}

async fn read_http_head(stream: &mut tokio::net::TcpStream) -> String {
	let mut buf = Vec::new();
	let mut byte = [0u8; 1];
	tokio::time::timeout(Duration::from_secs(5), async {
		while !buf.ends_with(b"\r\n\r\n") {
			stream.read_exact(&mut byte).await.unwrap();
			buf.push(byte[0]);
		}
	})
	.await
	.expect("HTTP response head");
	String::from_utf8_lossy(&buf).into_owned()
}

/// Builds a single-port discovery Service for activation tests.
pub(crate) fn test_service(name: &str, namespace: &str, hostname: &str, port: u16) -> Service {
	Service {
		name: name.into(),
		namespace: namespace.into(),
		hostname: hostname.into(),
		ports: HashMap::from([(port, port)]),
		..Default::default()
	}
}

/// Builds a single-endpoint `LocalWorkload` backing `namespace/hostname` on `port`.
fn test_workload_idx(
	name: &str,
	idx: usize,
	namespace: &str,
	hostname: &str,
	port: u16,
	addr: SocketAddr,
) -> LocalWorkload {
	let uid = format!("{name}-{idx}");
	LocalWorkload {
		workload: Workload {
			uid: uid.clone().into(),
			name: uid.into(),
			namespace: namespace.into(),
			workload_ips: vec![addr.ip()],
			..Default::default()
		},
		services: HashMap::from([(
			format!("{namespace}/{hostname}"),
			HashMap::from([(port, addr.port())]),
		)]),
	}
}

fn test_workload(
	name: &str,
	namespace: &str,
	hostname: &str,
	port: u16,
	addr: SocketAddr,
) -> LocalWorkload {
	test_workload_idx(name, 0, namespace, hostname, port, addr)
}

/// Syncs `svc` into discovery with an optional single endpoint, updating `prev` in place.
pub(crate) fn sync_single_service(
	inputs: &ProxyInputs,
	prev: &mut DiscoveryPreviousState,
	svc: Service,
	endpoint: Option<SocketAddr>,
) {
	let endpoints: Vec<SocketAddr> = endpoint.into_iter().collect();
	sync_service_endpoints(inputs, prev, svc, &endpoints);
}

/// Syncs `svc` into discovery with `endpoints`, updating `prev` in place.
pub(crate) fn sync_service_endpoints(
	inputs: &ProxyInputs,
	prev: &mut DiscoveryPreviousState,
	svc: Service,
	endpoints: &[SocketAddr],
) {
	let port = *svc.ports.keys().next().expect("service defines a port");
	let workloads = endpoints
		.iter()
		.enumerate()
		.map(|(idx, addr)| {
			test_workload_idx(&svc.name, idx, &svc.namespace, &svc.hostname, port, *addr)
		})
		.collect();
	let old = std::mem::take(prev);
	*prev = inputs
		.stores
		.discovery
		.sync_local(vec![svc], workloads, old)
		.unwrap();
}

fn service() -> Service {
	test_service("checkout", NAMESPACE, HOSTNAME, PORT)
}

fn workload(addr: SocketAddr) -> LocalWorkload {
	test_workload("checkout", NAMESPACE, HOSTNAME, PORT, addr)
}

fn service_target(port: Option<u16>) -> PolicyTarget {
	PolicyTarget::Backend(BackendTarget::Service {
		hostname: HOSTNAME.into(),
		namespace: NAMESPACE.into(),
		port,
	})
}

fn backend_policy(key: &str, target: PolicyTarget, policy: BackendTrafficPolicy) -> TargetedPolicy {
	TargetedPolicy {
		key: key.into(),
		name: None,
		creation_timestamp: 0,
		target,
		inheritance: Default::default(),
		policy: PolicyType::Backend(policy),
	}
}

fn activation_policy(policy: Policy) -> TargetedPolicy {
	targeted_activation_policy("activation", service_target(Some(PORT)), policy)
}

fn targeted_activation_policy(key: &str, target: PolicyTarget, policy: Policy) -> TargetedPolicy {
	backend_policy(key, target, BackendTrafficPolicy::Activation(policy))
}

fn checkout_request() -> crate::http::Request {
	::http::Request::builder()
		.uri("http://checkout/")
		.body(Body::empty())
		.unwrap()
}

fn checkout_reference() -> SimpleBackendReference {
	SimpleBackendReference::Service {
		name: service_key(),
		port: PORT,
	}
}

/// Same Service with an explicit load balancer, so syncing it rebuilds the `EndpointSet` and
/// leaves any `Arc<Service>` resolved earlier with the old, empty set.
fn rebuilt_service() -> Service {
	Service {
		load_balancer: Some(LoadBalancer {
			routing_preferences: vec![],
			mode: LoadBalancerMode::Standard,
			health_policy: LoadBalancerHealthPolicy::AllowAll,
		}),
		..service()
	}
}

fn registry_len(registry: &ActivationRegistry) -> usize {
	registry.services.lock().unwrap().len()
}

pub(crate) fn pending_count(inputs: &ProxyInputs, backend: &str) -> i64 {
	inputs
		.metrics
		.activation
		.pending_requests
		.get_or_create(&BackendLabels {
			backend: strng::new(backend).into(),
		})
		.get()
}

pub(crate) fn outcome_count(
	inputs: &ProxyInputs,
	backend: &str,
	outcome: ActivationOutcome,
) -> u64 {
	inputs
		.metrics
		.activation
		.requests
		.get_or_create(&ActivationLabels {
			backend: strng::new(backend).into(),
			outcome,
		})
		.get()
}

struct Gate {
	reached: tokio::sync::mpsc::UnboundedReceiver<()>,
	release: Arc<tokio::sync::Semaphore>,
}

#[derive(Clone)]
struct GateHandle {
	reached: tokio::sync::mpsc::UnboundedSender<()>,
	release: Arc<tokio::sync::Semaphore>,
}

impl GateHandle {
	async fn park(&self) {
		let _ = self.reached.send(());
		self.release.acquire().await.unwrap().forget();
	}
}

impl Gate {
	fn new() -> (Self, GateHandle) {
		let (reached_tx, reached) = tokio::sync::mpsc::unbounded_channel();
		let release = Arc::new(tokio::sync::Semaphore::new(0));
		(
			Self {
				reached,
				release: release.clone(),
			},
			GateHandle {
				reached: reached_tx,
				release,
			},
		)
	}

	async fn wait_reached(&mut self, msg: &str) {
		tokio::time::timeout(Duration::from_secs(5), self.reached.recv())
			.await
			.expect(msg)
			.unwrap();
	}

	fn received_nothing(&mut self) -> bool {
		self.reached.try_recv().is_err()
	}

	fn release_one(&self) {
		self.release.add_permits(1);
	}
}

/// A discovery write stalled on another thread while it holds the lock.
struct StalledWriter {
	release: std::sync::mpsc::Sender<()>,
	thread: std::thread::JoinHandle<anyhow::Result<DiscoveryPreviousState>>,
}

struct Harness {
	t: TestBind,
	prev: DiscoveryPreviousState,
	/// The default upstream, absent when the test supplies its own.
	mock: Option<MockServer>,
	/// Where the Service's endpoint points once synced.
	upstream: SocketAddr,
}

impl Harness {
	/// A gateway whose only route sends every request to the checkout Service, which starts with no
	/// endpoints.
	async fn new(policy: Policy) -> Self {
		Self::with_policy(activation_policy(policy)).await
	}

	async fn with_policy(policy: TargetedPolicy) -> Self {
		Self::with_policies(vec![policy], simple_mock().await)
	}

	fn with_policies(policies: Vec<TargetedPolicy>, mock: MockServer) -> Self {
		let mut h = Self::with_upstream(policies, *mock.address());
		h.mock = Some(mock);
		h
	}

	/// Like `with_policies`, with the Service's endpoint at `upstream` instead of a mock server.
	fn with_upstream(policies: Vec<TargetedPolicy>, upstream: SocketAddr) -> Self {
		let mut route = basic_named_route("unused".into());
		route.backends[0].target = BackendReference::Service {
			name: service_key(),
			port: PORT,
		}
		.into();
		let mut t = setup_proxy_test("{}").unwrap();
		// The test client has no metrics by default, so requests_active would never move.
		let pi = Arc::make_mut(&mut t.pi);
		pi.upstream = crate::client::Client::new(
			&pi.cfg.dns,
			None,
			pi.cfg.backend.clone(),
			Some(pi.metrics.clone()),
		);
		let mut t = t.with_bind(simple_bind()).with_route(route);
		for policy in policies {
			t.with_policy(policy);
		}
		let mut h = Self {
			t,
			prev: Default::default(),
			mock: None,
			upstream,
		};
		h.sync(false);
		h
	}

	fn inputs(&self) -> Arc<ProxyInputs> {
		self.t.inputs()
	}

	fn mock(&self) -> &MockServer {
		self.mock.as_ref().expect("the harness has a mock upstream")
	}

	/// The Service currently in discovery.
	fn service(&self) -> Arc<Service> {
		self
			.inputs()
			.stores
			.read_discovery()
			.services
			.get_by_namespaced_host(&service_key())
			.expect("service exists")
	}

	fn sync(&mut self, with_endpoint: bool) {
		self.sync_service(service(), with_endpoint);
	}

	fn sync_service(&mut self, svc: Service, with_endpoint: bool) {
		sync_single_service(
			&self.inputs(),
			&mut self.prev,
			svc,
			with_endpoint.then_some(self.upstream),
		);
	}

	/// Starts a write that syncs the Service, with an endpoint if `with_endpoint`, and returns once
	/// it holds the discovery lock. The lock stays held until [`Self::finish_write`].
	fn spawn_stalled_writer(&mut self, with_endpoint: bool) -> StalledWriter {
		self.spawn_stalled_writer_service(service(), with_endpoint)
	}

	/// Like [`Self::spawn_stalled_writer`], syncing a custom `Service` snapshot.
	fn spawn_stalled_writer_service(&mut self, svc: Service, with_endpoint: bool) -> StalledWriter {
		let (locked_tx, locked_rx) = std::sync::mpsc::channel();
		let (release, release_rx) = std::sync::mpsc::channel::<()>();
		let discovery = self.inputs().stores.discovery.clone();
		let prev = std::mem::take(&mut self.prev);
		let workloads = if with_endpoint {
			vec![workload(self.upstream)]
		} else {
			vec![]
		};
		let thread = std::thread::spawn(move || {
			discovery.sync_local_stalled(vec![svc], workloads, prev, || {
				locked_tx.send(()).unwrap();
				// The timeout only bounds a broken test.
				let _ = release_rx.recv_timeout(Duration::from_secs(5));
			})
		});
		locked_rx.recv().unwrap();
		StalledWriter { release, thread }
	}

	/// Releases a stalled write, asserting it still held the lock until now.
	fn finish_write(&mut self, writer: StalledWriter) {
		assert!(!writer.thread.is_finished());
		writer.release.send(()).unwrap();
		self.prev = writer.thread.join().unwrap().unwrap();
	}

	fn remove_service(&mut self) {
		let prev = std::mem::take(&mut self.prev);
		self.prev = self
			.inputs()
			.stores
			.discovery
			.sync_local(vec![], vec![], prev)
			.unwrap();
	}

	fn client(&self) -> Client<MemoryConnector, Body> {
		self.t.serve_http(BIND_KEY)
	}

	fn pending(&self) -> i64 {
		pending_count(&self.inputs(), BACKEND)
	}

	fn active(&self) -> i64 {
		self
			.inputs()
			.metrics
			.requests_active
			.get_or_create(&BackendLabels {
				backend: strng::new(BACKEND).into(),
			})
			.get()
	}

	fn outcomes(&self, outcome: ActivationOutcome) -> u64 {
		outcome_count(&self.inputs(), BACKEND, outcome)
	}

	/// Asserts that only `want` outcomes were recorded, `count` times.
	fn assert_only_outcome(&self, want: ActivationOutcome, count: u64) {
		for outcome in ALL_OUTCOMES {
			let expected = if outcome == want { count } else { 0 };
			assert_eq!(self.outcomes(outcome), expected, "{}", outcome.as_str());
		}
	}

	/// Asserts that no activation attempt was recorded.
	fn assert_no_outcomes(&self) {
		for outcome in ALL_OUTCOMES {
			assert_eq!(self.outcomes(outcome), 0, "{}", outcome.as_str());
		}
	}

	async fn wait_for(&self, what: &str, mut f: impl FnMut(&Self) -> bool) {
		tokio::time::timeout(Duration::from_secs(5), async {
			while !f(self) {
				tokio::time::sleep(Duration::from_millis(2)).await;
			}
		})
		.await
		.unwrap_or_else(|_| panic!("{what} never happened"));
	}

	async fn wait_for_pending(&self, want: i64) {
		self
			.wait_for(&format!("pending gauge to reach {want}"), |h| {
				h.pending() == want
			})
			.await
	}

	fn spawn_get(&self) -> tokio::task::JoinHandle<StatusCode> {
		let client = self.client();
		tokio::spawn(async move {
			send_request(client, Method::GET, "http://checkout/")
				.await
				.status()
		})
	}

	/// Spawns a hold for the Service, as a request routed to it would. Tests abort it while held.
	fn spawn_hold(&self, pol: Policy) -> tokio::task::JoinHandle<()> {
		let inputs = self.inputs();
		let svc = self.service();
		tokio::spawn(async move {
			let res = hold_for_endpoints(&inputs, &pol, &svc, PORT, None).await;
			panic!("the hold must stay parked until aborted: {res:?}");
		})
	}
}
