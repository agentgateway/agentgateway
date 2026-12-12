use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use ::http::StatusCode;
use prometheus_client::metrics::gauge::Gauge;
use quick_cache::sync::Cache;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tonic::{Code, Status};
use tonic_types::{ErrorDetail, StatusExt};

use super::ateattr::{ResumeDisposition, RouteOutcome};
use super::{ActorRef, CACHE_CAPACITY, RESUME_ACTOR_RPC, TRACE_POLICY_KIND, valid_resource_name};
use crate::http::{PolicyResponse, Request, Response};
use crate::proxy::dtrace::{Severity, pol_event};
use crate::proxy::httpproxy::PolicyClient;
use crate::proxy::{ProxyError, dtrace};
use crate::store::RequestPolicyTrait;
use crate::telemetry::log::RequestLog;
use crate::telemetry::metrics::{OutboundCallKind, OutboundCallSubtype};
use crate::types::agent::{SimpleBackendReferenceWithPolicies, Target};
use crate::*;

const TARGET_ACTOR_HEADER: &str = "ate-target-actor";
const RESUME_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_PARKING_BUDGET: Duration = Duration::from_secs(5);
const DEFAULT_PARKING_MAX: usize = 1024;
const DEFAULT_PARKING_RETRY_INTERVAL: Duration = Duration::from_millis(100);
const DEFAULT_PARKING_RETRY_FACTOR: f64 = 1.1;
const DEFAULT_ACTOR_PORT: u16 = 80;
const DEFAULT_CONNECT_TARGET_PORT: NonZeroU16 = NonZeroU16::new(8443).unwrap();
const TARGET_PORT_HEADER: &str = "x-ate-target-port";
pub(crate) const STALE_ASSIGNMENT_HEADER: &str = "x-ate-assignment-stale";
const ERROR_INFO_DOMAIN: &str = "ate.dev";
const REASON_API_UNAVAILABLE: &str = "API_UNAVAILABLE";
const REASON_LOT_FULL: &str = "LOT_FULL";

#[derive(Debug, Clone, thiserror::Error)]
enum ResumeError {
	#[error("{0}")]
	Status(Status),
	#[error("{0}")]
	InvalidResponse(String),
	#[error("request parking capacity exhausted")]
	ParkingFull,
}

impl ResumeError {
	fn route_outcome(&self) -> RouteOutcome {
		match self {
			Self::ParkingFull => RouteOutcome::NoCapacity,
			Self::InvalidResponse(_) => RouteOutcome::ResumeError,
			Self::Status(status) => match status.code() {
				Code::Cancelled => RouteOutcome::Cancelled,
				Code::DeadlineExceeded => RouteOutcome::Timeout,
				Code::ResourceExhausted => RouteOutcome::NoCapacity,
				Code::FailedPrecondition => RouteOutcome::FailedPrecondition,
				Code::Aborted => RouteOutcome::LockConflict,
				Code::NotFound => RouteOutcome::NotFound,
				Code::Unavailable => RouteOutcome::Unavailable,
				Code::PermissionDenied => RouteOutcome::Denied,
				_ => RouteOutcome::ResumeError,
			},
		}
	}

	fn into_proxy_error(self, actor: &ActorRef) -> ProxyError {
		let (status, body, reason) = match self {
			Self::ParkingFull => (
				StatusCode::SERVICE_UNAVAILABLE,
				format!("actor {:?} request parking capacity exhausted", actor.name),
				Some(REASON_LOT_FULL.to_owned()),
			),
			Self::Status(status) => {
				let code = status.code();
				let message = status.message();
				if code == Code::ResourceExhausted && message == "no worker has room for the actor" {
					return ProxyError::SubstrateIngressCapacityExhausted;
				}
				let reason = status_reason(&status)
					.or_else(|| (code == Code::Unavailable).then(|| REASON_API_UNAVAILABLE.to_owned()));
				let (http_status, body) = match code {
					Code::NotFound => (
						StatusCode::NOT_FOUND,
						format!("actor {:?} not found", actor.name),
					),
					Code::FailedPrecondition | Code::Aborted | Code::ResourceExhausted => (
						StatusCode::SERVICE_UNAVAILABLE,
						format!("actor {:?} unavailable: {message}", actor.name),
					),
					Code::Unavailable => (
						StatusCode::SERVICE_UNAVAILABLE,
						format!("actor {:?} unavailable", actor.name),
					),
					Code::DeadlineExceeded => (
						StatusCode::GATEWAY_TIMEOUT,
						format!("actor {:?} request timed out", actor.name),
					),
					Code::PermissionDenied => (
						StatusCode::FORBIDDEN,
						format!("actor {:?} access denied", actor.name),
					),
					Code::Unauthenticated => (
						StatusCode::UNAUTHORIZED,
						format!("actor {:?} authentication required", actor.name),
					),
					_ => (
						StatusCode::INTERNAL_SERVER_ERROR,
						format!("error resuming actor {:?}", actor.name),
					),
				};
				(http_status, body, reason)
			},
			Self::InvalidResponse(_) => (
				StatusCode::INTERNAL_SERVER_ERROR,
				format!("error resuming actor {:?}", actor.name),
				None,
			),
		};
		ProxyError::SubstrateIngressFailed(status, body, reason)
	}
}

fn status_reason(status: &Status) -> Option<String> {
	status
		.get_error_details_vec()
		.into_iter()
		.find_map(|detail| match detail {
			ErrorDetail::ErrorInfo(info)
				if info.domain == ERROR_INFO_DOMAIN && !info.reason.is_empty() =>
			{
				Some(info.reason)
			},
			_ => None,
		})
}

#[derive(Debug, Clone)]
struct CachedAssignment {
	target: SocketAddr,
	worker_spiffe_sans: Arc<[crate::transport::tls::ExtendedServerName]>,
	expires_at: Instant,
	generation: u64,
	resumed: bool,
	uid: Option<String>,
}

#[derive(Clone, Copy)]
enum ResolutionSource {
	Request,
	Cache,
	AteApi,
}

impl ResolutionSource {
	fn name(self) -> &'static str {
		match self {
			Self::Request => "request",
			Self::Cache => "cache",
			Self::AteApi => "ateApi",
		}
	}

	fn cached(self) -> bool {
		matches!(self, Self::Request | Self::Cache)
	}
}

struct Resolved {
	assignment: CachedAssignment,
	source: ResolutionSource,
	resume: ResumeDisposition,
}

type ResolutionResult = Result<Resolved, (ResumeError, ResolutionSource)>;

struct AssignmentCache {
	entries: Cache<ActorRef, Result<CachedAssignment, ResumeError>>,
	next_generation: AtomicU64,
}

impl std::fmt::Debug for AssignmentCache {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("AssignmentCache").finish_non_exhaustive()
	}
}

impl AssignmentCache {
	fn remove_generation(&self, actor: &ActorRef, generation: u64) {
		self.entries.remove_if(
			actor,
			|entry| matches!(entry, Ok(cached) if cached.generation == generation),
		);
	}
}

#[derive(Clone)]
pub(crate) struct SubstrateRequestState {
	actor: ActorRef,
	connect_authority: String,
	ingress: SubstrateIngress,
	client: PolicyClient,
	current: Option<CachedAssignment>,
	resume: ResumeDisposition,
	route_duration: Duration,
	route_outcome: Option<RouteOutcome>,
}

fn default_cache_ttl() -> Duration {
	Duration::from_secs(5)
}

fn default_cache() -> Arc<AssignmentCache> {
	Arc::new(AssignmentCache {
		entries: Cache::new(CACHE_CAPACITY),
		next_generation: AtomicU64::new(0),
	})
}

fn default_parking_budget() -> Duration {
	DEFAULT_PARKING_BUDGET
}

fn default_parking_max() -> usize {
	DEFAULT_PARKING_MAX
}

fn default_parking_retry_interval() -> Duration {
	DEFAULT_PARKING_RETRY_INTERVAL
}

fn default_parking_retry_factor() -> f64 {
	DEFAULT_PARKING_RETRY_FACTOR
}

fn default_connect_target_port() -> NonZeroU16 {
	DEFAULT_CONNECT_TARGET_PORT
}

// Regular HTTP requests have no actor-port contract, so their frontend
// authority must not leak a proxy or port-forward port into actor selection.
fn actor_port(authority: &::http::uri::Authority, from_connect_tunnel: bool) -> u16 {
	if from_connect_tunnel {
		authority.port_u16().unwrap_or(DEFAULT_ACTOR_PORT)
	} else {
		DEFAULT_ACTOR_PORT
	}
}

/// Bounds requests held while an actor is waiting for capacity to resume.
#[apply(schema!)]
pub struct RequestParking {
	/// Maximum time to wait for the actor to become routable.
	#[serde(default = "default_parking_budget", with = "serde_dur")]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	pub budget: Duration,
	/// Maximum concurrent requests that may wait for actor resumption. Set to 0 to disable parking.
	#[serde(default = "default_parking_max")]
	pub max: usize,
	/// Initial delay between ResumeActor retries while parked.
	#[serde(default = "default_parking_retry_interval", with = "serde_dur")]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	pub retry_interval: Duration,
	/// Multiplier applied to the delay after each parked retry.
	#[serde(default = "default_parking_retry_factor")]
	pub retry_factor: f64,
}

impl RequestParking {
	fn default_config() -> Self {
		Self {
			budget: default_parking_budget(),
			max: default_parking_max(),
			retry_interval: default_parking_retry_interval(),
			retry_factor: default_parking_retry_factor(),
		}
	}

	fn enabled(&self) -> bool {
		self.max > 0
	}

	fn budget(&self) -> Duration {
		if !self.enabled() {
			RESUME_TIMEOUT
		} else if !self.budget.is_zero() {
			self.budget
		} else {
			DEFAULT_PARKING_BUDGET
		}
	}

	fn retry_interval(&self) -> Duration {
		if self.retry_interval.is_zero() {
			DEFAULT_PARKING_RETRY_INTERVAL
		} else {
			self.retry_interval
		}
	}
}

impl Default for RequestParking {
	fn default() -> Self {
		Self::default_config()
	}
}

/// Resolves Substrate actors through the ate-api for dynamic route backends.
#[apply(schema!)]
pub struct SubstrateIngress {
	/// Backend that receives ResumeActor calls and policies used when connecting to it.
	#[serde(flatten)]
	pub target: SimpleBackendReferenceWithPolicies,
	/// Port on the resumed worker pod's atunnel CONNECT listener. Defaults to 8443.
	#[serde(default = "default_connect_target_port")]
	#[cfg_attr(feature = "schema", schemars(with = "std::num::NonZeroU16"))]
	pub connect_target_port: NonZeroU16,
	/// How long successful actor assignments are reused. Defaults to 5s; 0s disables reuse.
	#[serde(default = "default_cache_ttl", with = "serde_dur")]
	#[cfg_attr(feature = "schema", schemars(with = "String"))]
	pub cache_ttl: Duration,
	/// Bounded request parking while a suspended actor is waiting for worker capacity.
	#[serde(default)]
	pub request_parking: RequestParking,
	#[serde(skip, default = "default_cache")]
	#[cfg_attr(feature = "schema", schemars(skip))]
	cache: Arc<AssignmentCache>,
	#[serde(skip, default)]
	#[cfg_attr(feature = "schema", schemars(skip))]
	parking_slots: Arc<OnceLock<Arc<Semaphore>>>,
}

struct ParkingPermit {
	_permit: OwnedSemaphorePermit,
	active: Gauge,
}

impl Drop for ParkingPermit {
	fn drop(&mut self) {
		self.active.dec();
	}
}

impl SubstrateIngress {
	async fn resume_actor(
		&self,
		client: &PolicyClient,
		actor: &ActorRef,
	) -> Result<
		(
			SocketAddr,
			Arc<[crate::transport::tls::ExtendedServerName]>,
			bool,
			Option<String>,
		),
		ResumeError,
	> {
		let budget = self.request_parking.budget();
		let deadline = tokio::time::Instant::now() + budget;
		let result = async {
			let client = client.with_outbound(OutboundCallKind::Policy, OutboundCallSubtype::Substrate);
			let channel = self.target.grpc_channel(client.clone());
			let mut control = protos::ateapi::control_client::ControlClient::new(channel);
			let message = protos::ateapi::ResumeActorRequest {
				actor: Some(protos::ateapi::ObjectRef {
					atespace: actor.atespace.clone(),
					name: actor.name.clone(),
				}),
			};
			let mut delay = self.request_parking.retry_interval();
			let mut last_retry_status = None;
			loop {
				let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
				if remaining.is_zero() {
					return Err(ResumeError::Status(last_retry_status.unwrap_or_else(
						|| Status::deadline_exceeded(format!("ResumeActor timed out after {budget:?}")),
					)));
				}
				let response = {
					let mut request = tonic::Request::new(message.clone());
					let mut span =
						client.start_grpc_span(&mut request, self.target.target.as_ref(), RESUME_ACTOR_RPC);
					if let Some(span) = span.as_deref_mut() {
						span.rename_span("substrate.ateapi.v1.Control/ResumeActor");
					}
					let response = dtrace::scope_future(
						Some(TRACE_POLICY_KIND),
						tokio::time::timeout(remaining, control.resume_actor(request)),
					)
					.await;
					if let Some(span) = span.as_deref_mut() {
						match &response {
							Ok(result) => span.record_grpc_result(result),
							Err(_) => {
								span.record_grpc_error(&tonic::Status::deadline_exceeded("ResumeActor timed out"))
							},
						}
					}
					response
				};
				match response {
					Ok(Ok(response)) => {
						let response = response.into_inner();
						let resumed = response.resumed;
						let actor = response.actor.ok_or_else(|| {
							ResumeError::InvalidResponse(
								"ResumeActor response did not include an actor".to_owned(),
							)
						})?;
						let uid = actor
							.metadata
							.map(|metadata| metadata.uid)
							.filter(|uid| !uid.is_empty());
						let assignment = actor
							.status
							.and_then(|status| status.worker_assignment)
							.ok_or_else(|| {
								ResumeError::InvalidResponse(
									"ResumeActor response did not include a worker assignment".to_owned(),
								)
							})?;
						let worker_pod_ip = assignment.worker_pod_ips.first().ok_or_else(|| {
							ResumeError::InvalidResponse(
								"ResumeActor worker assignment did not include a pod IP".to_owned(),
							)
						})?;
						let ip = worker_pod_ip.parse::<IpAddr>().map_err(|error| {
							ResumeError::InvalidResponse(format!(
								"invalid worker_assignment.worker_pod_ips[0] {worker_pod_ip:?}: {error}"
							))
						})?;
						let worker_spiffe_id = assignment.worker_spiffe_id;
						if worker_spiffe_id.is_empty() {
							return Err(ResumeError::InvalidResponse(
								"ResumeActor worker assignment did not include a worker SPIFFE ID".to_owned(),
							));
						}
						let spiffe_id = worker_spiffe_id
							.parse::<::spiffe::SpiffeId>()
							.map_err(|error| {
								ResumeError::InvalidResponse(format!(
									"invalid worker_assignment.worker_spiffe_id {worker_spiffe_id:?}: {error}"
								))
							})?;
						if spiffe_id.path().is_empty() {
							return Err(ResumeError::InvalidResponse(format!(
								"worker_assignment.worker_spiffe_id {worker_spiffe_id:?} must include a workload path"
							)));
						}
						let worker_spiffe_sans = Arc::from([crate::transport::tls::ExtendedServerName::URI(
							spiffe_id.to_string(),
						)]);
						return Ok((
							SocketAddr::new(ip, self.connect_target_port.get()),
							worker_spiffe_sans,
							resumed,
							uid,
						));
					},
					Ok(Err(status)) if self.retryable_while_parked(&status) => {
						last_retry_status = Some(status);
						let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
						tokio::time::sleep(delay.min(remaining)).await;
						delay = delay.mul_f64(self.request_parking.retry_factor.max(1.0));
					},
					Ok(Err(status)) => {
						return Err(ResumeError::Status(status));
					},
					Err(_) => {
						return Err(ResumeError::Status(last_retry_status.unwrap_or_else(
							|| Status::deadline_exceeded(format!("ResumeActor timed out after {budget:?}")),
						)));
					},
				}
			}
		};
		result.await
	}

	fn acquire_parking_slot(&self, active: &Gauge) -> Result<Option<ParkingPermit>, ResumeError> {
		if !self.request_parking.enabled() {
			return Ok(None);
		}
		let slots = self
			.parking_slots
			.get_or_init(|| Arc::new(Semaphore::new(self.request_parking.max)));
		let permit = slots
			.clone()
			.try_acquire_owned()
			.map_err(|_| ResumeError::ParkingFull)?;
		active.inc();
		Ok(Some(ParkingPermit {
			_permit: permit,
			active: active.clone(),
		}))
	}

	fn retryable_while_parked(&self, status: &Status) -> bool {
		matches!(status.code(), Code::Aborted)
			|| (self.request_parking.enabled()
				&& matches!(status.code(), Code::ResourceExhausted | Code::Unavailable))
	}

	async fn resolve(&self, client: &PolicyClient, actor: ActorRef) -> ResolutionResult {
		// Cached assignments need no parking slot. Every cache miss, including a
		// follower waiting for another request's in-flight resolution, does: this
		// is the bounded set of parked requests.
		if let Some(cached) = self.cache.entries.get(&actor) {
			match cached {
				Ok(cached) if cached.expires_at > Instant::now() => {
					return Ok(Resolved {
						assignment: cached,
						source: ResolutionSource::Cache,
						resume: ResumeDisposition::None,
					});
				},
				Ok(expired) => self.cache.remove_generation(&actor, expired.generation),
				Err(_) => {
					self.cache.entries.remove_if(&actor, |entry| entry.is_err());
				},
			}
		}
		let _parking_permit = self
			.acquire_parking_slot(&client.inputs.metrics.substrate_request_parking_active)
			.map_err(|error| (error, ResolutionSource::Request))?;
		loop {
			match self.cache.entries.get_value_or_guard_async(&actor).await {
				Ok(Ok(cached)) if cached.expires_at > Instant::now() => {
					let resume = ResumeDisposition::for_resumed(cached.resumed, true);
					return Ok(Resolved {
						assignment: cached,
						source: ResolutionSource::Cache,
						resume,
					});
				},
				Ok(Ok(expired)) => {
					self.cache.remove_generation(&actor, expired.generation);
				},
				Ok(Err(error)) => {
					self.cache.entries.remove_if(&actor, |entry| entry.is_err());
					return Err((error, ResolutionSource::Cache));
				},
				Err(guard) => {
					let result = self.resume_actor(client, &actor).await.map(
						|(target, worker_spiffe_sans, resumed, uid)| CachedAssignment {
							target,
							worker_spiffe_sans,
							expires_at: Instant::now() + self.cache_ttl,
							generation: self.cache.next_generation.fetch_add(1, Ordering::Relaxed),
							resumed,
							uid,
						},
					);
					let _ = guard.insert(result.clone());
					match &result {
						Err(_) => {
							self.cache.entries.remove_if(&actor, |entry| entry.is_err());
						},
						Ok(cached) if self.cache_ttl.is_zero() => {
							self.cache.remove_generation(&actor, cached.generation);
						},
						Ok(_) => {},
					}
					return result
						.map(|assignment| Resolved {
							resume: ResumeDisposition::for_resumed(assignment.resumed, false),
							assignment,
							source: ResolutionSource::AteApi,
						})
						.map_err(|error| (error, ResolutionSource::AteApi));
				},
			}
		}
	}
}

impl SubstrateRequestState {
	pub(crate) fn resume(&self) -> ResumeDisposition {
		self.resume
	}

	pub(crate) fn route_duration(&self) -> Duration {
		self.route_duration
	}

	pub(crate) fn route_outcome(&self) -> Option<RouteOutcome> {
		self.route_outcome
	}

	/// The authority sent to atunnel when proxying a raw CONNECT tunnel. Actor
	/// selection is carried separately in `ate-target-actor`, so this preserves
	/// the caller's target host and port as application metadata.
	pub(crate) fn connect_authority(&self) -> String {
		self.connect_authority.clone()
	}

	pub(crate) fn target_actor_header(&self) -> ::http::HeaderValue {
		::http::HeaderValue::try_from(format!("{}/{}", self.actor.atespace, self.actor.name))
			.expect("validated actor reference is a valid header value")
	}

	pub(crate) fn actor_uid(&self) -> Option<String> {
		self
			.current
			.as_ref()
			.and_then(|current| current.uid.clone())
	}

	pub(crate) fn worker_spiffe_sans(
		&self,
	) -> Option<Arc<[crate::transport::tls::ExtendedServerName]>> {
		self
			.current
			.as_ref()
			.map(|current| current.worker_spiffe_sans.clone())
	}

	pub(crate) async fn resolve_target(&mut self) -> Result<Target, ProxyError> {
		if let Some(current) = self.current.as_ref() {
			self.route_outcome = Some(RouteOutcome::Ok);
			pol_event!(
				TRACE_POLICY_KIND,
				Severity::Info,
				details = serde_json::json!({
					"operation": "resumeActor",
					"actor": self.actor.name,
					"atespace": self.actor.atespace,
					"source": ResolutionSource::Request.name(),
					"cached": true,
					"lookedUp": false,
					"resume": ResumeDisposition::None.as_str(),
					"target": current.target.to_string(),
				}),
			);
			return Ok(Target::Address(current.target));
		}
		let started = tokio::time::Instant::now();
		let resolution = self.ingress.resolve(&self.client, self.actor.clone()).await;
		self.route_duration = self.route_duration.saturating_add(started.elapsed());
		match resolution {
			Ok(Resolved {
				assignment,
				source,
				resume,
			}) => {
				self.route_outcome = Some(RouteOutcome::Ok);
				let target = assignment.target;
				pol_event!(
					TRACE_POLICY_KIND,
					Severity::Info,
					details = serde_json::json!({
						"operation": "resumeActor",
						"actor": self.actor.name,
						"atespace": self.actor.atespace,
						"source": source.name(),
						"cached": source.cached(),
						"lookedUp": matches!(source, ResolutionSource::AteApi),
						"resume": resume.as_str(),
						"target": target.to_string(),
					}),
				);
				// Policy events describe a single resolution attempt; this describes the request. A
				// stale-assignment retry can therefore log `triggered` while its last event says `none`.
				self.resume = self.resume.max(resume);
				self.current = Some(assignment);
				Ok(Target::Address(target))
			},
			Err((error, source)) => {
				self.route_outcome = Some(error.route_outcome());
				pol_event!(
					TRACE_POLICY_KIND,
					Severity::Error,
					details = serde_json::json!({
						"operation": "resumeActor",
						"actor": self.actor.name,
						"atespace": self.actor.atespace,
						"source": source.name(),
						"cached": source.cached(),
						"lookedUp": matches!(source, ResolutionSource::AteApi),
						"resume": ResumeDisposition::None.as_str(),
						"error": error.to_string(),
					}),
				);
				match &error {
					ResumeError::Status(status) => warn!(
						actor = self.actor.name,
						atespace = self.actor.atespace,
						grpc.code = ?status.code(),
						grpc.message = status.message(),
						"substrate ResumeActor failed"
					),
					ResumeError::InvalidResponse(message) => warn!(
						actor = self.actor.name,
						atespace = self.actor.atespace,
						error = message,
						"substrate ResumeActor returned an invalid response"
					),
					ResumeError::ParkingFull => warn!(
						actor = self.actor.name,
						atespace = self.actor.atespace,
						"substrate request parking capacity exhausted"
					),
				}
				Err(error.into_proxy_error(&self.actor))
			},
		}
	}

	pub(crate) fn evict(&mut self) {
		if let Some(current) = self.current.take() {
			self
				.ingress
				.cache
				.remove_generation(&self.actor, current.generation);
		}
	}
}

pub(crate) fn is_stale_assignment(response: &Response) -> bool {
	response.status() == StatusCode::MISDIRECTED_REQUEST
		&& response
			.headers()
			.get(STALE_ASSIGNMENT_HEADER)
			.is_some_and(|value| value == "true")
}

pub(crate) fn stale_assignment_unavailable() -> Response {
	::http::Response::builder()
		.status(StatusCode::SERVICE_UNAVAILABLE)
		.body(crate::http::Body::empty())
		.expect("a static status-only response is valid")
}

impl RequestPolicyTrait for SubstrateIngress {
	async fn apply(
		&self,
		client: &PolicyClient,
		log: &mut RequestLog,
		req: &mut Request,
	) -> Result<PolicyResponse, ProxyError> {
		let connect_authority = req
			.extensions()
			.get::<crate::transport::stream::ConnectAuthority>()
			.map(|authority| authority.0.as_str());
		let from_connect_tunnel = connect_authority.is_some();
		// The application request authority is forwarded unchanged. Its port only
		// selects an actor port for CONNECT traffic; regular HTTP addresses port 80.
		let authority = connect_authority
			.map(ToOwned::to_owned)
			.or_else(|| {
				req
					.uri()
					.authority()
					.map(|authority| authority.as_str().to_owned())
			})
			.unwrap_or_else(|| crate::http::get_host(req).unwrap_or_default().to_owned());
		let authority = authority
			.parse::<::http::uri::Authority>()
			.map_err(|error| {
				ProxyError::SubstrateIngressFailed(
					StatusCode::NOT_FOUND,
					format!("invalid actor authority {authority:?}: {error}"),
					None,
				)
			})?;
		let actor_port = actor_port(&authority, from_connect_tunnel);
		let connect_authority = format!("{}:{actor_port}", authority.host());
		let target_actor_headers = if let Some(source) = req
			.extensions()
			.get::<crate::cel::SourceContext>()
			.filter(|source| source.connect_headers.contains_key(TARGET_ACTOR_HEADER))
		{
			&source.connect_headers
		} else {
			req.headers()
		};
		let target_actor = single_header(target_actor_headers, TARGET_ACTOR_HEADER);
		let Some((atespace, name)) = target_actor
			.and_then(|target| target.split_once('/'))
			.filter(|(_, name)| !name.contains('/'))
			.filter(|(atespace, name)| valid_resource_name(atespace) && valid_resource_name(name))
		else {
			return Err(ProxyError::SubstrateIngressFailed(
				StatusCode::NOT_FOUND,
				format!("invalid {TARGET_ACTOR_HEADER:?}: expected <atespace>/<actor>"),
				None,
			));
		};

		let actor = ActorRef {
			atespace: atespace.to_owned(),
			name: name.to_owned(),
		};
		log.ate_actor_name = Some(actor.name.clone());
		log.ate_atespace = Some(actor.atespace.clone());
		// Ordinary atunnel ingress uses this header to select the actor port and
		// strips it before forwarding. Raw CONNECT carries the port in its
		// authority instead, which atunnel parses directly.
		if req.method() != ::http::Method::CONNECT {
			req.headers_mut().insert(
				::http::header::HeaderName::from_static(TARGET_PORT_HEADER),
				::http::HeaderValue::from(actor_port),
			);
		}
		req.extensions_mut().insert(SubstrateRequestState {
			actor,
			connect_authority,
			ingress: self.clone(),
			client: client.clone(),
			current: None,
			resume: ResumeDisposition::None,
			route_duration: Duration::ZERO,
			route_outcome: None,
		});
		Ok(PolicyResponse::default())
	}
}

fn single_header<'a>(headers: &'a ::http::HeaderMap, name: &str) -> Option<&'a str> {
	let mut values = headers.get_all(name).iter();
	values
		.next()
		.filter(|_| values.next().is_none())
		.and_then(|value| value.to_str().ok())
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;
	use std::sync::atomic::{AtomicUsize, Ordering};
	use std::time::{Duration, Instant};

	use ::http::Method;
	use protos::ateapi::control_server::{Control, ControlServer};
	use protos::ateapi::{
		Actor, ActorStatus, EgressPolicy, GetActorEgressPolicyRequest, GetActorRequest,
		ResumeActorRequest, ResumeActorResponse,
	};
	use tonic::{Request as GrpcRequest, Response as GrpcResponse, Status};
	use wiremock::matchers::{header, method};
	use wiremock::{Mock, MockServer, ResponseTemplate};

	use super::{STALE_ASSIGNMENT_HEADER, TARGET_ACTOR_HEADER};
	use crate::strng;
	use crate::test_helpers::proxymock::{
		basic_named_route, send_request_headers, setup_proxy_test, simple_bind,
	};
	use crate::types::agent::{Backend, ResourceName};

	#[test]
	fn default_connect_target_port_matches_atunnel_connect_ingress() {
		assert_eq!(super::default_connect_target_port().get(), 8443);
	}

	#[tokio::test]
	async fn capacity_error_preserves_client_message() {
		for (status, expected) in [
			(
				Status::resource_exhausted("no worker has room for the actor"),
				"no worker has room for the actor",
			),
			(
				Status::resource_exhausted("secret backend detail"),
				"ingress failed",
			),
			(
				Status::unavailable("secret backend detail"),
				"ingress failed",
			),
		] {
			let error = super::ResumeError::Status(status).into_proxy_error(&super::ActorRef {
				atespace: "my-space".to_owned(),
				name: "my-actor".to_owned(),
			});
			let response = error.into_response_with_grpc(false);
			assert_eq!(response.status(), ::http::StatusCode::SERVICE_UNAVAILABLE);
			assert_eq!(
				crate::http::read_resp_body(response)
					.await
					.unwrap()
					.as_ref(),
				expected.as_bytes()
			);
		}
	}

	#[test]
	fn resume_errors_keep_substrate_route_outcomes() {
		for (error, expected) in [
			(
				super::ResumeError::Status(Status::permission_denied("denied")),
				super::RouteOutcome::Denied,
			),
			(
				super::ResumeError::Status(Status::not_found("missing")),
				super::RouteOutcome::NotFound,
			),
			(
				super::ResumeError::Status(Status::unavailable("down")),
				super::RouteOutcome::Unavailable,
			),
			(
				super::ResumeError::ParkingFull,
				super::RouteOutcome::NoCapacity,
			),
		] {
			assert_eq!(error.route_outcome(), expected);
		}
	}

	#[test]
	fn actor_port_uses_default_port_for_http_and_connect_port_for_tunnels() {
		let authority = "application.example:43123"
			.parse::<::http::uri::Authority>()
			.unwrap();

		assert_eq!(super::actor_port(&authority, false), 80);
		assert_eq!(super::actor_port(&authority, true), 43123);
	}

	#[test]
	fn duplicate_target_actor_headers_are_rejected() {
		let mut headers = ::http::HeaderMap::new();
		headers.append(TARGET_ACTOR_HEADER, "one/actor".parse().unwrap());
		headers.append(TARGET_ACTOR_HEADER, "two/actor".parse().unwrap());
		assert!(super::single_header(&headers, TARGET_ACTOR_HEADER).is_none());
	}

	const TEST_WORKER_SPIFFE_ID: &str = "spiffe://cluster.local/ns/ate-system/sa/ateworker";

	#[derive(Clone)]
	struct MockControl {
		pod_ips: Vec<String>,
		worker_spiffe_id: String,
		calls: Arc<AtomicUsize>,
		resumed: bool,
	}

	#[tonic::async_trait]
	impl Control for MockControl {
		async fn get_actor(
			&self,
			_request: GrpcRequest<GetActorRequest>,
		) -> Result<GrpcResponse<Actor>, Status> {
			Err(Status::unimplemented("not used"))
		}

		async fn resume_actor(
			&self,
			request: GrpcRequest<ResumeActorRequest>,
		) -> Result<GrpcResponse<ResumeActorResponse>, Status> {
			let actor = request.into_inner().actor.unwrap();
			if actor.name != "my-actor" || actor.atespace != "my-space" {
				return Err(Status::invalid_argument("wrong actor"));
			}
			self.calls.fetch_add(1, Ordering::Relaxed);
			Ok(GrpcResponse::new(ResumeActorResponse {
				actor: Some(Actor {
					status: Some(ActorStatus {
						state: 0,
						worker_assignment: Some(protos::ateapi::WorkerAssignment {
							worker_pod_ips: self.pod_ips.clone(),
							worker_spiffe_id: self.worker_spiffe_id.clone(),
						}),
					}),
					..Default::default()
				}),
				resumed: self.resumed,
			}))
		}

		async fn get_actor_egress_policy(
			&self,
			_request: GrpcRequest<GetActorEgressPolicyRequest>,
		) -> Result<GrpcResponse<EgressPolicy>, Status> {
			Err(Status::unimplemented("not used"))
		}

		async fn mint_actor_jwt(
			&self,
			_request: GrpcRequest<protos::ateapi::MintActorJwtRequest>,
		) -> Result<GrpcResponse<protos::ateapi::MintActorJwtResponse>, Status> {
			Err(Status::unimplemented("not used"))
		}

		async fn mint_actor_certificate(
			&self,
			_request: GrpcRequest<protos::ateapi::MintActorCertificateRequest>,
		) -> Result<GrpcResponse<protos::ateapi::MintActorCertificateResponse>, Status> {
			Err(Status::unimplemented("not used"))
		}
	}

	async fn spawn_spiffe_tls_forwarder(
		upstream_addr: std::net::SocketAddr,
		uri_san: &str,
	) -> (
		std::net::SocketAddr,
		crate::http::backendtls::BackendTLS,
		tokio::task::JoinHandle<()>,
	) {
		let ca_key = rcgen::KeyPair::generate().unwrap();
		let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
		ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
		let ca_cert = ca_params.self_signed(&ca_key).unwrap();
		let ca_pem = ca_cert.pem().into_bytes();
		let issuer = rcgen::Issuer::new(ca_params, ca_key);

		let leaf_key = rcgen::KeyPair::generate().unwrap();
		let mut leaf_params = rcgen::CertificateParams::default();
		leaf_params.is_ca = rcgen::IsCa::NoCa;
		leaf_params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
		leaf_params
			.subject_alt_names
			.push(rcgen::SanType::URI(uri_san.try_into().unwrap()));
		let leaf_cert = leaf_params.signed_by(&leaf_key, &issuer).unwrap();

		let server_cfg = Arc::new(
			rustls::ServerConfig::builder_with_provider(crate::transport::tls::provider())
				.with_protocol_versions(crate::transport::tls::ALL_TLS_VERSIONS)
				.unwrap()
				.with_no_client_auth()
				.with_single_cert(
					vec![leaf_cert.der().clone()],
					crate::types::agent::parse_key(leaf_key.serialize_pem().as_bytes()).unwrap(),
				)
				.unwrap(),
		);
		let acceptor = tokio_rustls::TlsAcceptor::from(server_cfg);
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let addr = listener.local_addr().unwrap();
		let task = tokio::spawn(async move {
			while let Ok((stream, _)) = listener.accept().await {
				let acceptor = acceptor.clone();
				tokio::spawn(async move {
					let Ok(mut tls) = acceptor.accept(stream).await else {
						return;
					};
					if let Ok(mut upstream) = tokio::net::TcpStream::connect(upstream_addr).await {
						let _ = tokio::io::copy_bidirectional(&mut tls, &mut upstream).await;
					}
				});
			}
		});
		let backend_tls = crate::http::backendtls::ResolvedBackendTLS {
			root: Some(ca_pem),
			..Default::default()
		}
		.try_into()
		.unwrap();
		(addr, backend_tls, task)
	}

	#[tokio::test]
	async fn stale_assignment_retries_wait_for_assignment_convergence() {
		let actor = MockServer::start().await;
		let actor_calls = Arc::new(AtomicUsize::new(0));
		let responder_calls = actor_calls.clone();
		Mock::given(method("GET"))
			.and(header("host", "application.example"))
			.respond_with(move |_: &wiremock::Request| {
				if responder_calls.fetch_add(1, Ordering::Relaxed) < 2 {
					ResponseTemplate::new(421).insert_header(STALE_ASSIGNMENT_HEADER, "true")
				} else {
					ResponseTemplate::new(200)
				}
			})
			.mount(&actor)
			.await;
		let (tls_addr, backend_tls, _tls_task) =
			spawn_spiffe_tls_forwarder(*actor.address(), TEST_WORKER_SPIFFE_ID).await;
		let control_calls = Arc::new(AtomicUsize::new(0));
		let control = crate::test_helpers::spawn_service(ControlServer::new(MockControl {
			pod_ips: vec![tls_addr.ip().to_string(), "not-an-ip".to_owned()],
			worker_spiffe_id: TEST_WORKER_SPIFFE_ID.to_owned(),
			calls: control_calls.clone(),
			resumed: true,
		}))
		.await;

		let dynamic = crate::types::agent::BackendWithPolicies {
			backend: Backend::Dynamic(ResourceName::new("dynamic".into(), "".into()), None),
			inline_policies: vec![crate::types::agent::BackendTrafficPolicy::BackendTLS(
				backend_tls,
			)],
		};
		let mut proxy = setup_proxy_test("{}")
			.unwrap()
			.with_raw_backend(dynamic)
			.with_bind(simple_bind())
			.with_route(basic_named_route(strng::literal!("/dynamic")));
		proxy
			.attach_route_policy(serde_json::json!({
				"substrateIngress": {
					"host": control.address.to_string(),
					"connectTargetPort": tls_addr.port(),
					"cacheTtl": "5s"
				}
			}))
			.await;
		let client = proxy.serve_http("bind".into());

		let started = Instant::now();
		for _ in 0..2 {
			let response = send_request_headers(
				client.clone(),
				Method::GET,
				"http://application.example/",
				&[(TARGET_ACTOR_HEADER, "my-space/my-actor")],
			)
			.await;
			assert_eq!(response.status(), ::http::StatusCode::OK);
		}
		assert!(started.elapsed() >= Duration::from_millis(200));
		assert_eq!(actor_calls.load(Ordering::Relaxed), 4);
		assert_eq!(control_calls.load(Ordering::Relaxed), 3);
	}

	#[tokio::test]
	async fn stale_assignment_is_not_exposed_after_retries_are_exhausted() {
		let actor = MockServer::start().await;
		Mock::given(method("GET"))
			.and(header(
				"host",
				"my-actor.my-space.actors.resources.substrate.ate.dev",
			))
			.respond_with(ResponseTemplate::new(421).insert_header(STALE_ASSIGNMENT_HEADER, "true"))
			.mount(&actor)
			.await;
		let (tls_addr, backend_tls, _tls_task) =
			spawn_spiffe_tls_forwarder(*actor.address(), TEST_WORKER_SPIFFE_ID).await;
		let control = crate::test_helpers::spawn_service(ControlServer::new(MockControl {
			pod_ips: vec![tls_addr.ip().to_string()],
			worker_spiffe_id: TEST_WORKER_SPIFFE_ID.to_owned(),
			calls: Arc::new(AtomicUsize::new(0)),
			resumed: true,
		}))
		.await;

		let dynamic = crate::types::agent::BackendWithPolicies {
			backend: Backend::Dynamic(ResourceName::new("dynamic".into(), "".into()), None),
			inline_policies: vec![crate::types::agent::BackendTrafficPolicy::BackendTLS(
				backend_tls,
			)],
		};
		let mut proxy = setup_proxy_test("{}")
			.unwrap()
			.with_raw_backend(dynamic)
			.with_bind(simple_bind())
			.with_route(basic_named_route(strng::literal!("/dynamic")));
		proxy
			.attach_route_policy(serde_json::json!({
				"substrateIngress": {
					"host": control.address.to_string(),
					"connectTargetPort": tls_addr.port(),
				}
			}))
			.await;
		let response = send_request_headers(
			proxy.serve_http("bind".into()),
			Method::GET,
			"http://my-actor.my-space.actors.resources.substrate.ate.dev/",
			&[(TARGET_ACTOR_HEADER, "my-space/my-actor")],
		)
		.await;

		assert_eq!(response.status(), ::http::StatusCode::SERVICE_UNAVAILABLE);
		assert!(response.headers().get(STALE_ASSIGNMENT_HEADER).is_none());
	}

	#[tokio::test]
	async fn rejects_missing_or_invalid_worker_spiffe_id_without_caching() {
		for bad_spiffe_id in [
			"",
			"https://cluster.local/ns/ate-system/sa/ateworker",
			"spiffe://cluster.local",
			"not-a-spiffe-id",
		] {
			let control_calls = Arc::new(AtomicUsize::new(0));
			let control = crate::test_helpers::spawn_service(ControlServer::new(MockControl {
				pod_ips: vec!["127.0.0.1".to_owned()],
				worker_spiffe_id: bad_spiffe_id.to_owned(),
				calls: control_calls.clone(),
				resumed: true,
			}))
			.await;

			let dynamic = Backend::Dynamic(ResourceName::new("dynamic".into(), "".into()), None);
			let mut proxy = setup_proxy_test("{}")
				.unwrap()
				.with_raw_backend(dynamic.into())
				.with_bind(simple_bind())
				.with_route(basic_named_route(strng::literal!("/dynamic")));
			proxy
				.attach_route_policy(serde_json::json!({
					"substrateIngress": {
						"host": control.address.to_string(),
						"connectTargetPort": 8443,
						"cacheTtl": "5s"
					}
				}))
				.await;
			let client = proxy.serve_http("bind".into());

			for attempt in 1..=2 {
				let response = send_request_headers(
					client.clone(),
					Method::GET,
					"http://application.example/",
					&[(TARGET_ACTOR_HEADER, "my-space/my-actor")],
				)
				.await;
				assert_eq!(
					response.status(),
					::http::StatusCode::INTERNAL_SERVER_ERROR,
					"bad worker_spiffe_id {bad_spiffe_id:?} must fail closed on attempt {attempt}"
				);
			}
			assert_eq!(
				control_calls.load(Ordering::Relaxed),
				2,
				"invalid worker_spiffe_id {bad_spiffe_id:?} must not be cached"
			);
		}
	}
}
