use std::fmt::{Debug, Formatter};
use std::ops::{Deref, DerefMut};

use super::{
	Body, BufferLimit, apikey, auth, backendtls, basicauth, ext_authz, ext_proc, filters, jwt, oidc,
	substrate, transformation_cel,
};
use crate::proxy::httpproxy::DynamicBackendOverride;
use crate::telemetry::{log, trc, upstream};
use crate::transport::stream;
use crate::{cel, client, llm, mcp, proxy, types};

/// State owned by one gateway request. Connection attributes are copied at ingress.
/// Subrequests start empty unless their caller explicitly propagates state.
#[derive(Clone, Default)]
pub struct RequestContext {
	pub request_time: Option<cel::RequestTime>,
	pub tcp: Option<stream::TCPConnectionInfo>,
	pub tls: Option<Box<stream::TLSConnectionInfo>>,
	pub source: Option<Box<cel::SourceContext>>,
	pub destination: Option<Box<cel::DestinationContext>>,
	pub proxy: Option<Box<cel::ProxyContext>>,
	pub backend: Option<cel::BackendContext>,
	pub agent: Option<cel::AgentContext>,
	pub trace_parent: Option<Box<trc::TraceParent>>,
	pub span_writer: Option<log::SpanWriter>,
	pub(crate) outbound: Option<upstream::OutboundRequest>,
	pub(crate) upstream_target: Option<Box<upstream::UpstreamTarget>>,

	pub original_url: Option<filters::OriginalUrl>,
	pub path_match: Option<types::agent::PathMatch>,
	pub url_rewrite: Option<Box<filters::AppliedUrlRewrite>>,
	pub auto_hostname: Option<filters::AutoHostname>,
	pub buffer_limit: Option<BufferLimit>,
	pub deadline: Option<filters::RequestDeadline>,
	pub backend_timeout: Option<filters::BackendRequestTimeout>,
	pub connect_timeout: Option<client::ConnectTimeout>,
	pub waypoint: Option<proxy::WaypointService>,
	pub connect_authority: Option<Box<stream::ConnectAuthority>>,
	/// True when the selected HTTP listener terminated TLS.
	pub(crate) https_listener: bool,
	/// Use the gateway callout proxy for this request.
	pub(crate) callout: bool,
	/// Apply dynamic backend address validation to the resolved target.
	pub(crate) validate_address: bool,
	pub(crate) backend_override: Option<Box<DynamicBackendOverride>>,
	pub substrate: Option<Box<SubstrateRequestContext>>,

	pub jwt: Option<Box<jwt::Claims>>,
	/// True when `jwt` came from an OIDC policy, via a browser session or bearer JWT.
	pub oidc_authenticated: bool,
	pub api_key: Option<Box<apikey::Claims>>,
	pub basic_auth: Option<Box<basicauth::Claims>>,
	/// The challenge to return if a later policy requires Basic auth.
	pub(crate) basic_auth_challenge: Option<Box<basicauth::Error>>,
	pub authenticated_session: Option<oidc::AuthenticatedSession>,
	pub backend_auth: Option<auth::AppliedBackendAuthLocation>,
	pub model_access: Option<Box<apikey::ModelAccessPolicy>>,
	pub extauthz: Option<Box<ext_authz::ExtAuthzDynamicMetadata>>,
	pub extproc: Option<Box<ext_proc::ExtProcDynamicMetadata>>,
	pub metadata: Option<Box<transformation_cel::TransformationMetadata>>,

	pub llm: Option<Box<LlmRequestContext>>,
	pub aws_region: Option<Box<llm::bedrock::AwsRegion>>,
	pub aws_service: Option<Box<auth::aws::DefaultAwsServiceName>>,

	pub mcp: Option<Box<McpRequestContext>>,
	/// Captured before route policies can rewrite the path.
	pub(crate) reserved_oauth_path: bool,
}

/// State of requests handled by the LLM gateway.
#[derive(Clone, Default)]
pub struct LlmRequestContext {
	pub info: Option<cel::LLMContext>,
	pub request_model: Option<cel::RequestModel>,
	pub original_model: Option<llm::model_router::OriginalModel>,
}

/// State of requests handled by the MCP gateway.
#[derive(Clone, Default)]
pub struct McpRequestContext {
	pub info: Option<mcp::MCPInfo>,
	pub(crate) guardrails: Option<mcp::guardrails::McpGuardrailsDynamicMetadata>,
	pub(crate) challenge: Option<mcp::auth::McpResourceChallenge>,
	pub(crate) log: Option<log::AsyncLog<mcp::MCPInfo>>,
	pub(crate) guardrails_log: Option<log::McpGuardrailsLog>,
	pub(crate) protocol: Option<mcp::RequestProtocol>,
	pub(crate) client: Option<Box<mcp::McpHttpClient>>,
}

/// State of requests to or from Substrate actors.
#[derive(Clone, Default)]
pub struct SubstrateRequestContext {
	/// The actor that sent an egress request.
	pub(crate) actor: Option<substrate::ActorIdentity>,
	pub(crate) egress_protocol: Option<substrate::EgressRequestProtocol>,
	pub(crate) client_certificate: Option<backendtls::ClientCertificate>,
	/// The assignment of an ingress request to its target actor.
	pub(crate) ingress: Option<Box<substrate::SubstrateRequestState>>,
}

impl RequestContext {
	/// The LLM state, created if absent.
	pub fn llm(&mut self) -> &mut LlmRequestContext {
		self.llm.get_or_insert_default()
	}

	/// The MCP state, created if absent.
	pub fn mcp(&mut self) -> &mut McpRequestContext {
		self.mcp.get_or_insert_default()
	}

	/// The Substrate state, created if absent.
	pub fn substrate(&mut self) -> &mut SubstrateRequestContext {
		self.substrate.get_or_insert_default()
	}
}

/// Keep the context off the stack as the request moves through nested proxy futures.
#[derive(Clone, Default)]
pub struct Request<B = Body> {
	pub(crate) inner: http::Request<B>,
	pub ctx: Box<RequestContext>,
}

#[derive(Clone)]
pub struct Parts {
	pub(crate) inner: http::request::Parts,
	pub ctx: Box<RequestContext>,
}

impl<B: Debug> Debug for Request<B> {
	fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
		self.inner.fmt(f)
	}
}

impl<B> Deref for Request<B> {
	type Target = http::Request<B>;
	fn deref(&self) -> &Self::Target {
		&self.inner
	}
}

impl<B> DerefMut for Request<B> {
	fn deref_mut(&mut self) -> &mut Self::Target {
		&mut self.inner
	}
}

impl Debug for Parts {
	fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
		self.inner.fmt(f)
	}
}

impl Deref for Parts {
	type Target = http::request::Parts;
	fn deref(&self) -> &Self::Target {
		&self.inner
	}
}

impl DerefMut for Parts {
	fn deref_mut(&mut self) -> &mut Self::Target {
		&mut self.inner
	}
}

impl<B> Request<B> {
	pub fn new(body: B) -> Self {
		Self::from_http(http::Request::new(body))
	}

	pub fn from_http(inner: http::Request<B>) -> Self {
		Self {
			inner,
			ctx: Box::default(),
		}
	}

	/// Leave the gateway, discarding request-local state.
	pub fn into_http(self) -> http::Request<B> {
		self.inner
	}

	pub fn map<T>(self, f: impl FnOnce(B) -> T) -> Request<T> {
		Request {
			inner: self.inner.map(f),
			ctx: self.ctx,
		}
	}

	pub fn into_body(self) -> B {
		self.inner.into_body()
	}

	pub fn into_parts(self) -> (Parts, B) {
		let (inner, body) = self.inner.into_parts();
		(
			Parts {
				inner,
				ctx: self.ctx,
			},
			body,
		)
	}

	pub fn from_parts(parts: Parts, body: B) -> Self {
		Self {
			inner: http::Request::from_parts(parts.inner, body),
			ctx: parts.ctx,
		}
	}

	/// Take the handle hyper attaches to requests that can be upgraded.
	#[allow(
		clippy::disallowed_methods,
		reason = "hyper stores the upgrade handle in extensions"
	)]
	pub fn take_upgrade(&mut self) -> Option<hyper::upgrade::OnUpgrade> {
		self.extensions_mut().remove()
	}

	pub fn buffer_limit(&self) -> usize {
		self
			.ctx
			.buffer_limit
			.as_ref()
			.map_or(agent_http::DEFAULT_BUFFER_LIMIT, |limit| limit.0)
	}

	pub fn original_uri(&self) -> &http::Uri {
		self
			.ctx
			.original_url
			.as_ref()
			.map_or_else(|| self.uri(), |url| &url.0)
	}
}

impl Request {
	/// Edit HTTP parts while keeping the same body and context allocation.
	pub fn modify_parts(
		&mut self,
		f: impl FnOnce(&mut http::request::Parts, &mut RequestContext) -> anyhow::Result<()>,
	) -> anyhow::Result<()> {
		let (mut head, body) = std::mem::take(&mut self.inner).into_parts();
		let result = f(&mut head, &mut self.ctx);
		self.inner = http::Request::from_parts(head, body);
		result
	}

	// Axum owns the request between routing, authorization, and the runtime handler.
	#[allow(
		clippy::disallowed_methods,
		reason = "the context crosses axum in extensions"
	)]
	pub(crate) fn into_axum(self) -> axum::extract::Request {
		let mut req = self.inner.map(Body::into_boxed);
		req.extensions_mut().insert(self.ctx);
		req
	}

	#[allow(
		clippy::disallowed_methods,
		reason = "the context crosses axum in extensions"
	)]
	pub(crate) fn from_axum(mut request: axum::extract::Request) -> Self {
		let ctx = request.extensions_mut().remove().unwrap_or_default();
		Self {
			inner: request.map(Body::new),
			ctx,
		}
	}

	pub(crate) fn copy_connection_info(
		&mut self,
		connection: &stream::Extension,
	) -> stream::TCPConnectionInfo {
		let tcp = connection
			.get::<stream::TCPConnectionInfo>()
			.expect("tcp connection must be set")
			.clone();
		self.ctx.tcp = Some(tcp.clone());
		self.ctx.tls = connection
			.get::<stream::TLSConnectionInfo>()
			.cloned()
			.map(Box::new);
		tcp
	}

	pub fn replace_body_bytes(&mut self, bytes: bytes::Bytes) {
		self.body_mut().replace_bytes(bytes);
		self.headers_mut().remove(http::header::CONTENT_LENGTH);
	}

	pub fn builder() -> Builder {
		Builder(http::Request::builder())
	}
}

/// Delegate HTTP validation to the standard builder.
pub struct Builder(http::request::Builder);

impl Builder {
	pub fn method<T>(self, method: T) -> Self
	where
		T: TryInto<http::Method>,
		T::Error: Into<http::Error>,
	{
		Self(self.0.method(method))
	}

	pub fn uri<T>(self, uri: T) -> Self
	where
		T: TryInto<http::Uri>,
		T::Error: Into<http::Error>,
	{
		Self(self.0.uri(uri))
	}

	pub fn header<K, V>(self, key: K, value: V) -> Self
	where
		K: TryInto<http::HeaderName>,
		K::Error: Into<http::Error>,
		V: TryInto<http::HeaderValue>,
		V::Error: Into<http::Error>,
	{
		Self(self.0.header(key, value))
	}

	pub fn version(self, version: http::Version) -> Self {
		Self(self.0.version(version))
	}

	pub fn body<B>(self, body: B) -> http::Result<Request<B>> {
		self.0.body(body).map(Request::from_http)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	#[allow(
		clippy::disallowed_methods,
		reason = "checks that external extensions are preserved"
	)]
	fn context_survives_body_changes_and_axum_but_stays_out_of_http_egress() {
		#[derive(Clone)]
		struct External;
		let mut raw = http::Request::new(bytes::Bytes::from_static(b"hello"));
		raw.extensions_mut().insert(External);
		let mut req = Request::from_http(raw);
		req.ctx.buffer_limit = Some(BufferLimit(123));
		req.ctx.basic_auth = Some(Box::new(basicauth::Claims {
			username: "alice".into(),
		}));

		let (parts, body) = req.map(Body::from).into_parts();
		let req = Request::from_parts(parts, body);
		let mut req = Request::from_axum(req.into_axum());
		let copy = req.snapshot(false);
		req.ctx.basic_auth.as_mut().unwrap().username = "bob".into();
		let moved = req.snapshot(true);
		assert_eq!(copy.basic_auth.unwrap().username.as_str(), "alice");
		assert_eq!(moved.basic_auth.unwrap().username.as_str(), "bob");
		assert!(req.ctx.basic_auth.is_none());
		assert_eq!(req.buffer_limit(), 123);

		req.ctx.jwt = Some(Box::default());
		let raw = req.into_http();
		assert!(raw.extensions().get::<External>().is_some());
		assert_eq!(raw.extensions().len(), 1);
		assert!(Request::from_http(raw).ctx.jwt.is_none());
	}
}
