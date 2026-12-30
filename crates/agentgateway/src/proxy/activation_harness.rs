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
#[path = "activation_test.rs"]
mod core_tests;
#[path = "activation_grpc_test.rs"]
mod grpc_tests;
#[path = "activation_handoff_test.rs"]
mod handoff_tests;

const NAMESPACE: &str = "apps";
const HOSTNAME: &str = "checkout.apps.svc.cluster.local";
pub(crate) const PORT: u16 = 80;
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

pub(crate) fn service_key() -> NamespacedHostname {
	NamespacedHostname {
		namespace: NAMESPACE.into(),
		hostname: HOSTNAME.into(),
	}
}

pub(crate) fn policy(max_wait: Duration, max_pending_requests: u32) -> Policy {
	Policy {
		max_wait,
		max_pending_requests: NonZeroU32::new(max_pending_requests).unwrap(),
	}
}

async fn hold_for_endpoints(
	inputs: &ProxyInputs,
	policy: Policy,
	svc: &Arc<Service>,
	port: u16,
	deadline: Option<std::time::Instant>,
) -> Result<(Arc<Service>, GaugeGuard), ProxyError> {
	let mut extensions = ::http::Extensions::new();
	if let Some(deadline) = deadline {
		extensions.insert(RequestDeadline(deadline));
	}
	resolve_service(inputs, Some(&policy), svc, port, &extensions)
		.await
		.map(|(svc, demand)| (svc, demand.expect("activation applies")))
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

pub(crate) fn service() -> Service {
	Service {
		name: "checkout".into(),
		namespace: NAMESPACE.into(),
		hostname: HOSTNAME.into(),
		ports: HashMap::from([(PORT, PORT)]),
		..Default::default()
	}
}

pub(crate) fn workload(name: &str, port: u16, addr: SocketAddr) -> LocalWorkload {
	LocalWorkload {
		workload: Workload {
			uid: name.into(),
			name: name.into(),
			namespace: NAMESPACE.into(),
			workload_ips: vec![addr.ip()],
			..Default::default()
		},
		services: HashMap::from([(
			format!("{NAMESPACE}/{HOSTNAME}"),
			HashMap::from([(port, addr.port())]),
		)]),
	}
}

pub(crate) fn service_target(port: Option<u16>) -> PolicyTarget {
	PolicyTarget::Backend(BackendTarget::Service {
		hostname: HOSTNAME.into(),
		namespace: NAMESPACE.into(),
		port,
	})
}

pub(crate) fn backend_policy(
	key: &str,
	target: PolicyTarget,
	policy: BackendTrafficPolicy,
) -> TargetedPolicy {
	TargetedPolicy {
		key: key.into(),
		name: None,
		creation_timestamp: 0,
		target,
		inheritance: Default::default(),
		policy: PolicyType::Backend(policy),
	}
}

pub(crate) fn activation_policy(policy: Policy) -> TargetedPolicy {
	targeted_activation_policy("activation", service_target(Some(PORT)), policy)
}

pub(crate) fn targeted_activation_policy(
	key: &str,
	target: PolicyTarget,
	policy: Policy,
) -> TargetedPolicy {
	backend_policy(key, target, BackendTrafficPolicy::Activation(policy))
}

pub(crate) fn rebuilt_service() -> Service {
	Service {
		load_balancer: Some(LoadBalancer {
			routing_preferences: vec![],
			mode: LoadBalancerMode::Standard,
			health_policy: LoadBalancerHealthPolicy::AllowAll,
		}),
		..service()
	}
}

fn pending_count(inputs: &ProxyInputs, backend: &str) -> i64 {
	inputs
		.metrics
		.activation
		.pending_requests
		.get_or_create(&BackendLabels {
			backend: strng::new(backend).into(),
		})
		.get()
}

fn outcome_count(inputs: &ProxyInputs, backend: &str, outcome: ActivationOutcome) -> u64 {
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

pub(crate) struct Gate {
	reached: tokio::sync::mpsc::UnboundedReceiver<()>,
	release: Arc<tokio::sync::Semaphore>,
}

#[derive(Clone)]
pub(crate) struct GateHandle {
	reached: tokio::sync::mpsc::UnboundedSender<()>,
	release: Arc<tokio::sync::Semaphore>,
}

impl GateHandle {
	pub(crate) async fn park(&self) {
		let _ = self.reached.send(());
		self.release.acquire().await.unwrap().forget();
	}
}

impl Gate {
	pub(crate) fn new() -> (Self, GateHandle) {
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

	pub(crate) async fn wait_reached(&mut self, msg: &str) {
		tokio::time::timeout(Duration::from_secs(5), self.reached.recv())
			.await
			.expect(msg)
			.unwrap();
	}

	fn received_nothing(&mut self) -> bool {
		self.reached.try_recv().is_err()
	}

	pub(crate) fn release_one(&self) {
		self.release.add_permits(1);
	}
}

pub(crate) async fn serve_upstream(router: axum::Router) -> SocketAddr {
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let addr = listener.local_addr().unwrap();
	tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
	addr
}

pub(crate) struct Harness {
	pub(crate) t: TestBind,
	prev: DiscoveryPreviousState,
	mock: Option<MockServer>,
	upstream: SocketAddr,
}

impl Harness {
	async fn new(policy: Policy) -> Self {
		Self::with_policies(vec![activation_policy(policy)], simple_mock().await)
	}

	fn with_policies(policies: Vec<TargetedPolicy>, mock: MockServer) -> Self {
		let mut h = Self::with_upstream(policies, *mock.address());
		h.mock = Some(mock);
		h
	}

	pub(crate) fn with_upstream(policies: Vec<TargetedPolicy>, upstream: SocketAddr) -> Self {
		let mut route = basic_named_route("unused".into());
		route.backends[0].target = BackendReference::Service {
			name: service_key(),
			port: PORT,
		}
		.into();
		let mut t = setup_proxy_test("{}").unwrap();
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

	pub(crate) fn inputs(&self) -> Arc<ProxyInputs> {
		self.t.inputs()
	}

	fn mock(&self) -> &MockServer {
		self.mock.as_ref().expect("the harness has a mock upstream")
	}

	pub(crate) fn service(&self) -> Arc<Service> {
		self
			.inputs()
			.stores
			.read_discovery()
			.services
			.get_by_namespaced_host(&service_key())
			.expect("service exists")
	}

	pub(crate) fn sync(&mut self, with_endpoint: bool) {
		self.sync_service(service(), with_endpoint);
	}

	fn sync_service(&mut self, svc: Service, with_endpoint: bool) {
		let workloads = with_endpoint.then(|| workload("checkout", PORT, self.upstream));
		self.sync_discovery(vec![svc], workloads.into_iter().collect());
	}

	pub(crate) fn sync_discovery(&mut self, services: Vec<Service>, workloads: Vec<LocalWorkload>) {
		let prev = std::mem::take(&mut self.prev);
		let discovery = &self.inputs().stores.discovery;
		self.prev = discovery.sync_local(services, workloads, prev).unwrap();
	}

	fn client(&self) -> Client<MemoryConnector, Body> {
		self.t.serve_http(BIND_KEY)
	}

	pub(crate) fn pending(&self) -> i64 {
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

	pub(crate) fn outcomes(&self, outcome: ActivationOutcome) -> u64 {
		outcome_count(&self.inputs(), BACKEND, outcome)
	}

	pub(crate) fn assert_only_outcome(&self, want: ActivationOutcome, count: u64) {
		for outcome in ALL_OUTCOMES {
			let expected = if outcome == want { count } else { 0 };
			assert_eq!(self.outcomes(outcome), expected, "{}", outcome.as_str());
		}
	}

	pub(crate) fn held(&self) -> u32 {
		let inputs = self.inputs();
		let services = inputs.activation.services.lock().unwrap();
		services.get(&service_key()).copied().unwrap_or(0)
	}

	fn assert_no_outcomes(&self) {
		for outcome in ALL_OUTCOMES {
			assert_eq!(self.outcomes(outcome), 0, "{}", outcome.as_str());
		}
	}

	pub(crate) async fn wait_for(&self, what: &str, mut f: impl FnMut(&Self) -> bool) {
		tokio::time::timeout(Duration::from_secs(5), async {
			while !f(self) {
				tokio::time::sleep(Duration::from_millis(2)).await;
			}
		})
		.await
		.unwrap_or_else(|_| panic!("{what} never happened"));
	}

	pub(crate) async fn wait_for_pending(&self, want: i64) {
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
}
