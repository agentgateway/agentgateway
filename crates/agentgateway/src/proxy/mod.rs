pub mod admission;
pub mod dtrace;
pub(crate) mod error_format;
mod gateway;
pub mod httpproxy;
pub mod policy_host;
pub mod proxy_protocol;
pub mod request_builder;
pub mod tcpproxy;
pub mod udpproxy;

use std::borrow::Cow;
use std::sync::{Arc, LazyLock};

use agent_policy::PolicyError;
use agent_pool::Error as HyperError;
pub use gateway::Gateway;
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use tonic::Code;

use crate::http::{HeaderValue, Response, StatusCode, ext_proc};
use crate::proxy::error_format::{ErrorFormat, openai_error_body};
use crate::types::agent::{
	Backend, BackendReference, BackendTargetRef, BackendWithPolicies, ResourceName, SimpleBackend,
	SimpleBackendReference, SimpleBackendWithPolicies,
};
use crate::types::discovery::Service;
use crate::*;

// grpc-message is percent-encoded. At minimum, space, percent, and control
// bytes must be escaped.
// https://github.com/grpc/grpc/blob/master/doc/PROTOCOL-HTTP2.md#responses
const GRPC_MESSAGE_ENCODE_SET: &AsciiSet = &CONTROLS.add(b' ').add(b'%');

impl ProxyError {
	pub fn as_reason(&self) -> ProxyResponseReason {
		match self {
			ProxyError::BindNotFound
			| ProxyError::ListenerNotFound
			| ProxyError::RouteNotFound
			| ProxyError::MisdirectedRequest
			| ProxyError::ServiceNotFound => ProxyResponseReason::NotFound,
			ProxyError::NoHealthyEndpoints
			| ProxyError::InvalidBackendType
			| ProxyError::DnsResolution { .. }
			| ProxyError::NoValidBackends
			| ProxyError::BackendDoesNotExist => ProxyResponseReason::NoHealthyBackend,
			ProxyError::UpgradeFailed(_, _)
			| ProxyError::InvalidRequest
			| ProxyError::MethodNotAllowed
			| ProxyError::ProcessingString(_)
			| ProxyError::Processing(_)
			| ProxyError::SubstrateEgressUnavailable(_)
			| ProxyError::SubstrateEgressMisconfigured(_)
			| ProxyError::RouteCycleDetected
			| ProxyError::InvalidListener(_)
			| ProxyError::Body(_)
			| ProxyError::Http(_)
			| ProxyError::BackendUnsupportedMirror
			| ProxyError::FilterError(_)
			| ProxyError::StaleAssignment => ProxyResponseReason::Internal,
			ProxyError::SubstrateIngressFailed(status, _, _) => substrate_ingress_reason(*status),
			ProxyError::SubstrateIngressCapacityExhausted => {
				substrate_ingress_reason(StatusCode::SERVICE_UNAVAILABLE)
			},
			ProxyError::AIRequest(error) => classify_ai_request(error).reason,
			ProxyError::AIResponse(error) => classify_ai_response(error).reason,
			ProxyError::JwtAuthenticationFailure(_) => ProxyResponseReason::JwtAuth,
			ProxyError::OidcFailure(_) => ProxyResponseReason::Oidc,
			ProxyError::Cors(_) => ProxyResponseReason::Internal,
			ProxyError::ModelRouter(e) => e.reason(),
			ProxyError::McpAuthenticationFailure(_, _) => ProxyResponseReason::JwtAuth,
			ProxyError::BasicAuthenticationFailure(_) => ProxyResponseReason::BasicAuth,
			ProxyError::APIKeyAuthenticationFailure(_) => ProxyResponseReason::APIKeyAuth,
			ProxyError::ExternalAuthorizationFailed(_) => ProxyResponseReason::ExtAuth,
			ProxyError::MCP(mcp::Error::RateLimited { .. }) => ProxyResponseReason::RateLimit,
			ProxyError::MCP(mcp::Error::Authorization(..)) => ProxyResponseReason::Authorization,
			ProxyError::MCP(_) => ProxyResponseReason::MCP,
			ProxyError::AuthorizationFailed
			| ProxyError::DynamicBackendAddressDenied
			| ProxyError::SubstrateEgressDenied(_)
			| ProxyError::SubstrateEgressUpgradeDenied(_)
			| ProxyError::CsrfValidationFailed => ProxyResponseReason::Authorization,
			ProxyError::BackendAuthenticationFailed(http::auth::BackendAuthError::Local(_)) => {
				ProxyResponseReason::Internal
			},
			ProxyError::UpstreamCallFailed(_)
			| ProxyError::UpstreamTCPCallFailed(_)
			| ProxyError::BackendAuthenticationFailed(
				http::auth::BackendAuthError::CredentialProvider(_),
			)
			| ProxyError::UpstreamTCPProxy(_)
			| ProxyError::UpstreamUDPSocket(_) => ProxyResponseReason::UpstreamFailure,
			ProxyError::RequestTimeout | ProxyError::UpstreamCallTimeout => ProxyResponseReason::Timeout,
			ProxyError::ExtProc(_) => ProxyResponseReason::ExtProc,
			ProxyError::RateLimitFailed
			| ProxyError::RateLimitExceeded { .. }
			| ProxyError::ConcurrencyLimitExceeded { .. }
			| ProxyError::RemoteRateLimitExceeded { .. }
			| ProxyError::BudgetExceeded(_) => ProxyResponseReason::RateLimit,
			ProxyError::GuardrailRejected { .. } => ProxyResponseReason::Guardrail,
			ProxyError::DirectResponse { reason, .. } => *reason,
			ProxyError::RequestLimitExceeded => ProxyResponseReason::Overload,
			ProxyError::RequestBodyBufferFailed(_) => ProxyResponseReason::InvalidRequest,
			ProxyError::ResponseBodyBufferFailed(_) => ProxyResponseReason::UpstreamFailure,
			ProxyError::RequestBodyReadFailed(_) => ProxyResponseReason::RequestBodyReadFailed,
		}
	}
}

fn substrate_ingress_reason(status: StatusCode) -> ProxyResponseReason {
	match status {
		StatusCode::NOT_FOUND => ProxyResponseReason::NotFound,
		StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => ProxyResponseReason::Authorization,
		StatusCode::TOO_MANY_REQUESTS => ProxyResponseReason::RateLimit,
		StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => ProxyResponseReason::Timeout,
		_ => ProxyResponseReason::Internal,
	}
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum ProxyResponseReason {
	/// A response from the upstream
	Upstream,
	/// A response was directly recorded
	DirectResponse,
	/// The requested resource couldn't be found
	NotFound,
	/// There was not an endpoint eligible to send traffic to
	NoHealthyBackend,
	/// Some internal error in processing occurred
	Internal,
	/// The client supplied an invalid request
	InvalidRequest,
	/// The request body could not be read
	RequestBodyReadFailed,
	/// JWT authentication failed
	JwtAuth,
	/// OIDC processing failed
	Oidc,
	/// Basic authentication failed
	BasicAuth,
	/// API Key authentication failed
	APIKeyAuth,
	/// External Authorization failed
	ExtAuth,
	/// Authorization failed
	Authorization,
	/// Request timed out
	Timeout,
	/// External processing failed
	ExtProc,
	/// Rate limit exceeded
	RateLimit,
	/// Rejected because the frontend is overloaded
	Overload,
	/// An LLM guardrail rejected the request
	Guardrail,
	/// A model router could not resolve a virtual model to a target
	ModelRouting,
	/// MCP
	MCP,
	/// The upstream request failed
	UpstreamFailure,
	/// The client disconnected before a response was produced
	DownstreamDisconnect,
}

impl Display for ProxyResponseReason {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "{:?}", self)
	}
}

/// Marks responses whose rate-limit headers come from a denying policy.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RateLimitDenied;

/// Unsafe, debugging only: return full internal error details to clients instead of generic messages.
pub(crate) static EXPOSE_ERROR_DETAILS: LazyLock<bool> = LazyLock::new(|| {
	let enabled =
		std::env::var("AGENTGATEWAY_UNSAFE_EXPOSE_ERROR_DETAILS").is_ok_and(|v| v == "true");
	if enabled {
		warn!(
			"AGENTGATEWAY_UNSAFE_EXPOSE_ERROR_DETAILS is enabled; internal error details are sent to clients"
		);
	}
	enabled
});

#[derive(thiserror::Error, Debug)]
pub enum ProxyError {
	#[error("bind not found")]
	BindNotFound,
	#[error("listener not found")]
	ListenerNotFound,
	#[error("invalid listener: {0}")]
	InvalidListener(Strng),
	#[error("route not found")]
	RouteNotFound,
	#[error("route delegation cycle detected")]
	RouteCycleDetected,
	#[error("misdirected request")]
	MisdirectedRequest,
	#[error("substrate worker assignment is stale")]
	StaleAssignment,
	#[error("no valid backends")]
	NoValidBackends,
	#[error("backend does not exist")]
	BackendDoesNotExist,
	#[error("DNS resolution failed for {host}: {reason}")]
	DnsResolution { host: Strng, reason: anyhow::Error },
	#[error("dynamic backend resolved to a prohibited address")]
	DynamicBackendAddressDenied,
	#[error("failed to apply filters: {0}")]
	FilterError(#[from] http::filters::Error),
	#[error("cors: {0}")]
	Cors(http::cors::Error),
	#[error("model router: {0}")]
	ModelRouter(crate::llm::model_router::Error),
	#[error("backend type cannot be used in mirror")]
	BackendUnsupportedMirror,
	#[error("authentication failure: {0}")]
	JwtAuthenticationFailure(http::jwt::TokenError),
	#[error("oidc failure: {0}")]
	OidcFailure(http::oidc::Error),
	#[error("mcp authentication failure: {0}")]
	McpAuthenticationFailure(Box<ProxyError>, mcp::auth::McpResourceChallenge),
	#[error("basic authentication failure: {0}")]
	BasicAuthenticationFailure(http::basicauth::Error),
	#[error("api key authentication failure: {0}")]
	APIKeyAuthenticationFailure(http::apikey::Error),
	#[error("CSRF validation failed")]
	CsrfValidationFailed,
	#[error("service not found")]
	ServiceNotFound,
	#[error("invalid backend type")]
	InvalidBackendType,
	#[error("no healthy backends")]
	NoHealthyEndpoints,
	#[error("external authorization failed")]
	ExternalAuthorizationFailed(Option<StatusCode>),
	#[error("authorization failed")]
	AuthorizationFailed,
	#[error("backend authentication failed: {0}")]
	BackendAuthenticationFailed(#[from] http::auth::BackendAuthError),
	#[error("parsing body: {0}")]
	Body(http::Error),
	#[error("upstream call failed: {0:?}")]
	UpstreamCallFailed(HyperError),
	#[error("upstream call timeout")]
	UpstreamCallTimeout,
	#[error("upstream tcp call failed: {0}")]
	UpstreamTCPCallFailed(http::Error),
	#[error("upstream tcp proxy failed: {0}")]
	UpstreamTCPProxy(agent_core::copy::CopyError),
	#[error("upstream udp socket failed: {0}")]
	UpstreamUDPSocket(std::io::Error),
	#[error("request timeout")]
	RequestTimeout,
	#[error("processing failed: {0}")]
	Processing(anyhow::Error),
	#[error("failed to process LLM request: {0}")]
	AIRequest(llm::AIError),
	#[error("failed to process LLM response: {0}")]
	AIResponse(llm::AIError),
	#[error("invalid http: {0}")]
	Http(#[from] ::http::Error),
	#[error("ext_proc failed: {0}")]
	ExtProc(#[from] ext_proc::Error),
	#[error("processing failed: {0}")]
	ProcessingString(String),
	#[error("{1}")]
	SubstrateIngressFailed(StatusCode, String, Option<String>),
	#[error("no worker has room for the actor")]
	SubstrateIngressCapacityExhausted,
	#[error("{0}")]
	SubstrateEgressDenied(String),
	#[error("{0}")]
	SubstrateEgressUpgradeDenied(&'static str),
	#[error("{0}")]
	SubstrateEgressUnavailable(String),
	#[error("{0}")]
	SubstrateEgressMisconfigured(String),
	#[error("rate limit exceeded")]
	RateLimitExceeded {
		limit: u64,
		remaining: u64,
		reset_seconds: u64,
	},
	#[error("concurrency limit exceeded")]
	ConcurrencyLimitExceeded { limit: u32, in_flight: u32 },
	// remote (RLS) denial; into_response_with_grpc builds the 429 body and headers
	#[error("rate limit exceeded")]
	RemoteRateLimitExceeded {
		status: Option<http::localratelimit::RateLimitStatus>,
		raw_body: Vec<u8>,
		response_headers: Box<http::HeaderMap>,
	},
	#[error(transparent)]
	BudgetExceeded(#[from] http::budget::BudgetExceeded),
	#[error("rate limit failed")]
	RateLimitFailed,
	#[error("request limit exceeded")]
	RequestLimitExceeded,
	#[error("request rejected by {guardrail} guardrail")]
	GuardrailRejected {
		guardrail: &'static str,
		response: Box<http::SyncResponse>,
	},
	#[error("invalid request")]
	InvalidRequest,
	#[error("method not allowed")]
	MethodNotAllowed,
	#[error("request body buffering failed: {0}")]
	RequestBodyBufferFailed(anyhow::Error),
	#[error("response body buffering failed: {0}")]
	ResponseBodyBufferFailed(anyhow::Error),
	#[error("reading request body failed: {0}")]
	RequestBodyReadFailed(anyhow::Error),
	#[error("request upgrade failed, backend tried {1:?} but {0:?} was requested")]
	UpgradeFailed(Option<HeaderValue>, Option<HeaderValue>),
	#[error("mcp: {0}")]
	MCP(mcp::Error),
	/// A complete response the gateway sends instead of the upstream's, such as a `directResponse`
	/// policy, a redirect, or an ext_authz deny. `reason` records which component produced it.
	#[error("direct response ({reason})")]
	DirectResponse {
		reason: ProxyResponseReason,
		response: Box<http::SyncResponse>,
	},
}

impl ProxyError {
	pub fn direct_response(response: Response) -> Self {
		Self::direct_response_from(ProxyResponseReason::DirectResponse, response)
	}

	pub fn direct_response_from(reason: ProxyResponseReason, response: Response) -> Self {
		ProxyError::DirectResponse {
			reason,
			response: Box::new(http::SyncResponse::new(response)),
		}
	}
}

impl From<http::cors::Error> for ProxyError {
	fn from(error: http::cors::Error) -> Self {
		match error.into_response() {
			Ok(response) => ProxyError::direct_response(response),
			Err(error) => ProxyError::Cors(error),
		}
	}
}

struct AIErrorClassification {
	status: StatusCode,
	reason: ProxyResponseReason,
}

fn classify_ai_request(error: &llm::AIError) -> AIErrorClassification {
	match error {
		llm::AIError::MissingField(_)
		| llm::AIError::MessageNotFound
		| llm::AIError::StreamingUnsupported
		| llm::AIError::UnsupportedModel
		| llm::AIError::UnsupportedContent
		| llm::AIError::UnsupportedConversion(_)
		| llm::AIError::RequestParsing(..) => AIErrorClassification {
			status: StatusCode::BAD_REQUEST,
			reason: ProxyResponseReason::InvalidRequest,
		},
		llm::AIError::ModelNotFound => AIErrorClassification {
			status: StatusCode::NOT_FOUND,
			reason: ProxyResponseReason::InvalidRequest,
		},
		llm::AIError::RequestTooLarge => AIErrorClassification {
			status: StatusCode::PAYLOAD_TOO_LARGE,
			reason: ProxyResponseReason::InvalidRequest,
		},
		llm::AIError::UnsupportedEncoding(_) => AIErrorClassification {
			status: StatusCode::UNSUPPORTED_MEDIA_TYPE,
			reason: ProxyResponseReason::InvalidRequest,
		},
		llm::AIError::RequestMarshal(_)
		| llm::AIError::ResponseParsing(_)
		| llm::AIError::IncompleteResponse
		| llm::AIError::InvalidResponse(_)
		| llm::AIError::ResponseMarshal(_)
		| llm::AIError::ResponseTooLarge
		| llm::AIError::PromptWebhookError
		| llm::AIError::ResponseDecoding(_)
		| llm::AIError::Encoding(_)
		| llm::AIError::JoinError(_) => AIErrorClassification {
			status: StatusCode::SERVICE_UNAVAILABLE,
			reason: ProxyResponseReason::Internal,
		},
	}
}

fn classify_ai_response(error: &llm::AIError) -> AIErrorClassification {
	match error {
		llm::AIError::ResponseParsing(_)
		| llm::AIError::IncompleteResponse
		| llm::AIError::InvalidResponse(_)
		| llm::AIError::ResponseTooLarge
		| llm::AIError::UnsupportedEncoding(_)
		| llm::AIError::UnsupportedConversion(_)
		| llm::AIError::UnsupportedContent
		| llm::AIError::ResponseDecoding(_) => AIErrorClassification {
			status: StatusCode::BAD_GATEWAY,
			reason: ProxyResponseReason::UpstreamFailure,
		},
		llm::AIError::PromptWebhookError => AIErrorClassification {
			status: StatusCode::SERVICE_UNAVAILABLE,
			reason: ProxyResponseReason::Internal,
		},
		llm::AIError::MissingField(_)
		| llm::AIError::ModelNotFound
		| llm::AIError::MessageNotFound
		| llm::AIError::StreamingUnsupported
		| llm::AIError::UnsupportedModel
		| llm::AIError::RequestTooLarge
		| llm::AIError::RequestParsing(..)
		| llm::AIError::RequestMarshal(_)
		| llm::AIError::ResponseMarshal(_)
		| llm::AIError::Encoding(_)
		| llm::AIError::JoinError(_) => AIErrorClassification {
			status: StatusCode::INTERNAL_SERVER_ERROR,
			reason: ProxyResponseReason::Internal,
		},
	}
}

impl ProxyError {
	#[allow(clippy::match_like_matches_macro)]
	pub fn is_retryable(&self) -> bool {
		match self {
			ProxyError::UpstreamCallFailed(_) => true,
			ProxyError::UpstreamCallTimeout => true,
			ProxyError::DnsResolution { .. } => true,
			ProxyError::MCP(mcp::Error::SendError(_, _, retryable)) => *retryable,
			_ => false,
		}
	}

	pub fn is_client_bearer_token_rejection(&self) -> bool {
		match self {
			Self::JwtAuthenticationFailure(crate::http::jwt::TokenError::CredentialRemoval(_)) => false,
			Self::JwtAuthenticationFailure(_) => true,
			Self::McpAuthenticationFailure(inner, _) => inner.is_client_bearer_token_rejection(),
			_ => false,
		}
	}

	/// A client-safe message. Keep Display and Debug for logs and diagnostics.
	pub fn external_message(&self) -> Cow<'static, str> {
		let msg = match self {
			ProxyError::MCP(e) => return e.external_message(),
			_ if *EXPOSE_ERROR_DETAILS => return self.to_string().into(),
			ProxyError::Cors(e) => return e.external_message(),
			ProxyError::ModelRouter(e) => return e.external_message(),
			// Client request errors only describe the client's own request, so keep their detail.
			ProxyError::AIRequest(e) if classify_ai_request(e).status.is_client_error() => {
				return self.to_string().into();
			},
			ProxyError::StaleAssignment => "service unavailable",
			ProxyError::AIRequest(_) => "failed to process LLM request",
			ProxyError::AIResponse(_) => "failed to process LLM response",
			ProxyError::SubstrateIngressFailed(..) => "ingress failed",
			ProxyError::SubstrateIngressCapacityExhausted => "no worker has room for the actor",
			ProxyError::SubstrateEgressDenied(_) => "actor egress policy denied",
			ProxyError::SubstrateEgressUpgradeDenied(message) => return (*message).into(),
			ProxyError::SubstrateEgressUnavailable(_) => "service unavailable",
			ProxyError::SubstrateEgressMisconfigured(_) => "internal error",
			ProxyError::RequestLimitExceeded => "request limit exceeded",
			ProxyError::GuardrailRejected { .. } => "request rejected by guardrail",
			ProxyError::DirectResponse { .. } => "direct response",
			ProxyError::BudgetExceeded(_) => "budget exceeded",
			ProxyError::RemoteRateLimitExceeded { .. } => "rate limit exceeded",
			ProxyError::BindNotFound => "bind not found",
			ProxyError::ListenerNotFound => "listener not found",
			ProxyError::RouteNotFound => "route not found",
			ProxyError::RouteCycleDetected => "route delegation cycle detected",
			ProxyError::InvalidListener(_) => "invalid listener configuration",
			ProxyError::MisdirectedRequest => "misdirected request",
			ProxyError::NoValidBackends
			| ProxyError::NoHealthyEndpoints
			| ProxyError::BackendDoesNotExist
			| ProxyError::ServiceNotFound
			| ProxyError::InvalidBackendType => "no backends available",
			ProxyError::DnsResolution { .. } => "dns resolution failed",
			ProxyError::FilterError(_) => "filter failed",
			ProxyError::DynamicBackendAddressDenied => "backend not allowed",
			ProxyError::BackendUnsupportedMirror
			| ProxyError::Processing(_)
			| ProxyError::ProcessingString(_) => "internal error",
			ProxyError::APIKeyAuthenticationFailure(_)
			| ProxyError::BasicAuthenticationFailure(_)
			| ProxyError::OidcFailure(_)
			| ProxyError::JwtAuthenticationFailure(_)
			| ProxyError::McpAuthenticationFailure(_, _) => "authentication failed",
			ProxyError::CsrfValidationFailed => "csrf validation failed",
			ProxyError::ExternalAuthorizationFailed(_) | ProxyError::AuthorizationFailed => {
				"authorization failed"
			},
			ProxyError::BackendAuthenticationFailed(_) => "backend authentication failed",
			ProxyError::Body(_) => "request body error",
			ProxyError::UpstreamCallFailed(e) => external_upstream_message(e),
			ProxyError::UpstreamCallTimeout | ProxyError::RequestTimeout => "request timeout",
			ProxyError::UpstreamTCPCallFailed(e) => external_upstream_message(e),
			ProxyError::UpstreamTCPProxy(_) | ProxyError::UpstreamUDPSocket(_) => {
				"upstream connection failed"
			},
			ProxyError::Http(_) => "invalid http",
			ProxyError::ExtProc(_) => "external processing failed",
			ProxyError::RateLimitExceeded { .. } => "rate limit exceeded",
			ProxyError::RateLimitFailed => "rate limit failed",
			ProxyError::ConcurrencyLimitExceeded { .. } => "concurrency limit exceeded",
			ProxyError::InvalidRequest => "invalid request",
			ProxyError::UpgradeFailed(_, _) => "request upgrade failed",
			ProxyError::MethodNotAllowed => "method not allowed",
			ProxyError::RequestBodyBufferFailed(_) => "request body too large",
			ProxyError::ResponseBodyBufferFailed(_) => "upstream response too large",
			ProxyError::RequestBodyReadFailed(_) => "could not read request body",
		};
		msg.into()
	}

	fn http_status(&self) -> StatusCode {
		match *self {
			ProxyError::BindNotFound => StatusCode::NOT_FOUND,
			ProxyError::ListenerNotFound => StatusCode::NOT_FOUND,
			ProxyError::RouteNotFound => StatusCode::NOT_FOUND,
			ProxyError::RouteCycleDetected => StatusCode::INTERNAL_SERVER_ERROR,
			ProxyError::InvalidListener(_) => StatusCode::INTERNAL_SERVER_ERROR,
			ProxyError::MisdirectedRequest => StatusCode::MISDIRECTED_REQUEST,
			ProxyError::StaleAssignment => StatusCode::SERVICE_UNAVAILABLE,
			ProxyError::NoValidBackends => StatusCode::INTERNAL_SERVER_ERROR,
			ProxyError::BackendDoesNotExist => StatusCode::INTERNAL_SERVER_ERROR,
			ProxyError::BackendUnsupportedMirror => StatusCode::INTERNAL_SERVER_ERROR,
			ProxyError::ServiceNotFound => StatusCode::INTERNAL_SERVER_ERROR,
			ProxyError::BackendAuthenticationFailed(ref error) => match error {
				http::auth::BackendAuthError::Local(_) => StatusCode::INTERNAL_SERVER_ERROR,
				http::auth::BackendAuthError::CredentialProvider(_) => StatusCode::BAD_GATEWAY,
			},
			ProxyError::InvalidBackendType => StatusCode::INTERNAL_SERVER_ERROR,
			ProxyError::ExtProc(_) => StatusCode::INTERNAL_SERVER_ERROR,
			ProxyError::CsrfValidationFailed => StatusCode::FORBIDDEN,

			ProxyError::UpgradeFailed(_, _) => StatusCode::BAD_GATEWAY,

			// Should it be 4xx?
			ProxyError::FilterError(_) => StatusCode::INTERNAL_SERVER_ERROR,
			ProxyError::Cors(ref e) => e.status(),
			ProxyError::ModelRouter(ref e) => e.status(),
			ProxyError::InvalidRequest => StatusCode::BAD_REQUEST,
			ProxyError::MethodNotAllowed => StatusCode::METHOD_NOT_ALLOWED,
			ProxyError::RequestBodyBufferFailed(_) => StatusCode::PAYLOAD_TOO_LARGE,
			ProxyError::ResponseBodyBufferFailed(_) => StatusCode::BAD_GATEWAY,
			ProxyError::RequestBodyReadFailed(_) => StatusCode::BAD_REQUEST,

			ProxyError::JwtAuthenticationFailure(http::jwt::TokenError::CredentialRemoval(_)) => {
				StatusCode::INTERNAL_SERVER_ERROR
			},
			ProxyError::JwtAuthenticationFailure(_) => StatusCode::UNAUTHORIZED,
			ProxyError::OidcFailure(ref error) => match error {
				http::oidc::Error::AuthenticationRequired => StatusCode::UNAUTHORIZED,
				http::oidc::Error::MissingSession
				| http::oidc::Error::InvalidSession
				| http::oidc::Error::MissingTransaction
				| http::oidc::Error::InvalidTransaction
				| http::oidc::Error::PolicyMismatch
				| http::oidc::Error::CsrfMismatch
				| http::oidc::Error::NonceMismatch
				| http::oidc::Error::InvalidCallback
				| http::oidc::Error::ProviderCallback(_) => StatusCode::BAD_REQUEST,
				http::oidc::Error::SessionCookieTooLarge
				| http::oidc::Error::TokenExchangeFailed(_)
				| http::oidc::Error::TokenEndpointRejected(_)
				| http::oidc::Error::MissingIdToken
				| http::oidc::Error::InvalidIdToken(_)
				| http::oidc::Error::Config(_)
				| http::oidc::Error::Http(_) => StatusCode::INTERNAL_SERVER_ERROR,
			},
			ProxyError::BasicAuthenticationFailure(ref e) => {
				if e.is_proxy() {
					StatusCode::PROXY_AUTHENTICATION_REQUIRED
				} else {
					StatusCode::UNAUTHORIZED
				}
			},
			ProxyError::APIKeyAuthenticationFailure(_) => StatusCode::UNAUTHORIZED,
			ProxyError::McpAuthenticationFailure(ref inner, _)
				if matches!(
					inner.as_ref(),
					ProxyError::JwtAuthenticationFailure(http::jwt::TokenError::CredentialRemoval(_))
				) =>
			{
				StatusCode::INTERNAL_SERVER_ERROR
			},
			ProxyError::McpAuthenticationFailure(_, _) => StatusCode::UNAUTHORIZED,
			ProxyError::AuthorizationFailed | ProxyError::DynamicBackendAddressDenied => {
				StatusCode::FORBIDDEN
			},
			ProxyError::SubstrateEgressDenied(_) | ProxyError::SubstrateEgressUpgradeDenied(_) => {
				StatusCode::FORBIDDEN
			},
			ProxyError::SubstrateEgressUnavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
			ProxyError::SubstrateEgressMisconfigured(_) => StatusCode::INTERNAL_SERVER_ERROR,
			ProxyError::ExternalAuthorizationFailed(status) => status.unwrap_or(StatusCode::FORBIDDEN),
			ProxyError::DnsResolution { .. } => StatusCode::SERVICE_UNAVAILABLE,
			ProxyError::NoHealthyEndpoints => StatusCode::SERVICE_UNAVAILABLE,
			ProxyError::UpstreamCallFailed(_) => StatusCode::SERVICE_UNAVAILABLE,
			ProxyError::UpstreamCallTimeout => StatusCode::GATEWAY_TIMEOUT,

			ProxyError::RequestTimeout => StatusCode::GATEWAY_TIMEOUT,
			ProxyError::Processing(_) => StatusCode::SERVICE_UNAVAILABLE,
			ProxyError::AIRequest(ref error) => classify_ai_request(error).status,
			ProxyError::AIResponse(ref error) => classify_ai_response(error).status,
			ProxyError::Http(_) => StatusCode::SERVICE_UNAVAILABLE,
			ProxyError::Body(_) => StatusCode::SERVICE_UNAVAILABLE,
			ProxyError::ProcessingString(_) => StatusCode::SERVICE_UNAVAILABLE,
			ProxyError::RequestLimitExceeded => StatusCode::SERVICE_UNAVAILABLE,
			ProxyError::SubstrateIngressFailed(status, _, _) => status,
			ProxyError::SubstrateIngressCapacityExhausted => StatusCode::SERVICE_UNAVAILABLE,
			ProxyError::RateLimitExceeded { .. } => StatusCode::TOO_MANY_REQUESTS,
			ProxyError::ConcurrencyLimitExceeded { .. } => StatusCode::TOO_MANY_REQUESTS,
			ProxyError::RemoteRateLimitExceeded { .. } => StatusCode::TOO_MANY_REQUESTS,
			ProxyError::BudgetExceeded(_) => StatusCode::TOO_MANY_REQUESTS,
			// Rate limit service communication failure is a server error (500), not a rate limit (429).
			// This matches Envoy's behavior (status_on_error defaults to 500).
			ProxyError::RateLimitFailed => StatusCode::INTERNAL_SERVER_ERROR,
			ProxyError::GuardrailRejected { ref response, .. } => response.status(),
			ProxyError::DirectResponse { ref response, .. } => response.status(),

			// Shouldn't happen on this path
			ProxyError::UpstreamTCPCallFailed(_) => StatusCode::INTERNAL_SERVER_ERROR,
			ProxyError::UpstreamTCPProxy(_) => StatusCode::INTERNAL_SERVER_ERROR,
			ProxyError::UpstreamUDPSocket(_) => StatusCode::INTERNAL_SERVER_ERROR,
			ProxyError::MCP(mcp::Error::MethodNotAllowed) => StatusCode::METHOD_NOT_ALLOWED,
			ProxyError::MCP(mcp::Error::GetStreamNotSupported) => StatusCode::METHOD_NOT_ALLOWED,
			ProxyError::MCP(mcp::Error::InvalidAccept) => StatusCode::NOT_ACCEPTABLE,
			ProxyError::MCP(mcp::Error::InvalidAcceptGet) => StatusCode::NOT_ACCEPTABLE,
			ProxyError::MCP(mcp::Error::InvalidContentType) => StatusCode::UNSUPPORTED_MEDIA_TYPE,
			ProxyError::MCP(mcp::Error::Deserialize(_)) => StatusCode::BAD_REQUEST,
			ProxyError::MCP(mcp::Error::PayloadTooLarge(_)) => StatusCode::PAYLOAD_TOO_LARGE,
			ProxyError::MCP(mcp::Error::StartSession(_)) => StatusCode::INTERNAL_SERVER_ERROR,
			ProxyError::MCP(mcp::Error::UnknownSession) => StatusCode::NOT_FOUND,
			ProxyError::MCP(mcp::Error::MissingSessionHeader) => StatusCode::BAD_REQUEST,
			ProxyError::MCP(mcp::Error::SessionIdRequired) => StatusCode::BAD_REQUEST,
			ProxyError::MCP(mcp::Error::InvalidSessionIdQuery) => StatusCode::UNPROCESSABLE_ENTITY,
			ProxyError::MCP(mcp::Error::InvalidSessionIdHeader) => StatusCode::BAD_REQUEST,
			ProxyError::MCP(mcp::Error::InvalidProtocolVersion) => StatusCode::BAD_REQUEST,
			ProxyError::MCP(mcp::Error::UnsupportedVersion { .. }) => StatusCode::BAD_REQUEST,
			ProxyError::MCP(mcp::Error::VersionMismatch(_)) => StatusCode::BAD_REQUEST,
			ProxyError::MCP(mcp::Error::HeaderBodyMismatch(_, _)) => StatusCode::BAD_REQUEST,
			ProxyError::MCP(mcp::Error::InvalidRoutingHeader(_, _)) => StatusCode::BAD_REQUEST,
			ProxyError::MCP(mcp::Error::MethodNotFound(_, _)) => StatusCode::NOT_FOUND,
			ProxyError::MCP(mcp::Error::InvalidParams(_, _)) => StatusCode::BAD_REQUEST,
			ProxyError::MCP(mcp::Error::CreateSseUrl(_)) => StatusCode::BAD_REQUEST,
			ProxyError::MCP(mcp::Error::EstablishGetStream(_)) => StatusCode::INTERNAL_SERVER_ERROR,
			ProxyError::MCP(mcp::Error::ForwardLegacySse(_)) => StatusCode::INTERNAL_SERVER_ERROR,
			ProxyError::MCP(mcp::Error::Stdio(_)) => StatusCode::INTERNAL_SERVER_ERROR,
			ProxyError::MCP(mcp::Error::OpenAPI(_)) => StatusCode::INTERNAL_SERVER_ERROR,
			ProxyError::MCP(mcp::Error::NoBackends) => StatusCode::SERVICE_UNAVAILABLE,
			ProxyError::MCP(mcp::Error::UpstreamError(ref e)) => e.status(),
			ProxyError::MCP(mcp::Error::SendError(..)) => StatusCode::INTERNAL_SERVER_ERROR,
			ProxyError::MCP(mcp::Error::Unavailable(_, _)) => StatusCode::SERVICE_UNAVAILABLE,
			// Note: we do not return a 401/403 here, as the obscure that it was rejected due to auth
			ProxyError::MCP(mcp::Error::Authorization(_, _, _)) => StatusCode::BAD_REQUEST,
			ProxyError::MCP(mcp::Error::McpGuardrails { .. }) => StatusCode::OK,
			ProxyError::MCP(mcp::Error::RateLimited { .. }) => StatusCode::OK,
		}
	}

	pub fn into_response_with_grpc(self, is_grpc_request: bool) -> Response {
		self.into_response_with_format(is_grpc_request, ErrorFormat::PlainText)
	}

	/// Whether `OpenAI` formatting applies to this error. Only gateway-originated authn/authz, rate
	/// limit, timeout and request-parsing failures are eligible; everything else (MCP, guardrails,
	/// direct responses, upstream passthrough, budget errors that already carry JSON) is left as-is.
	fn openai_formattable(&self, code: StatusCode) -> bool {
		match self {
			ProxyError::JwtAuthenticationFailure(_)
			| ProxyError::APIKeyAuthenticationFailure(_)
			| ProxyError::BasicAuthenticationFailure(_)
			| ProxyError::AuthorizationFailed
			| ProxyError::ExternalAuthorizationFailed(_)
			| ProxyError::RateLimitExceeded { .. }
			| ProxyError::ConcurrencyLimitExceeded { .. }
			| ProxyError::UpstreamCallTimeout
			| ProxyError::RequestTimeout => true,
			ProxyError::AIRequest(_) => code == StatusCode::BAD_REQUEST,
			_ => false,
		}
	}

	pub(crate) fn into_response_with_format(
		self,
		is_grpc_request: bool,
		format: ErrorFormat,
	) -> Response {
		let msg = self.external_message();
		let code = self.http_status();
		let this = match self {
			ProxyError::RemoteRateLimitExceeded {
				response_headers,
				raw_body,
				..
			} => {
				let mut rb = ::http::Response::builder()
					.status(code)
					.extension(RateLimitDenied);
				if let Some(hm) = rb.headers_mut() {
					*hm = *response_headers;
				}
				// A body supplied by the rate limit service is authoritative; only an empty one is replaced.
				let raw_body = match (format, raw_body.is_empty()) {
					(ErrorFormat::OpenAI, true) => {
						if let Some(hm) = rb.headers_mut() {
							hm.insert(
								hyper::header::CONTENT_TYPE,
								HeaderValue::from_static("application/json"),
							);
						}
						openai_error_body(code, &msg)
							.expect("429 has an OpenAI mapping")
							.into_bytes()
					},
					_ => raw_body,
				};
				return rb
					.body(http::Body::from(raw_body))
					.expect("static response must build");
			},
			ProxyError::GuardrailRejected { response, .. }
			| ProxyError::DirectResponse { response, .. } => return response.into_response(),
			ProxyError::ModelRouter(e) => match e.into_response() {
				Ok(response) => return response,
				Err(e) => ProxyError::ModelRouter(e),
			},
			ProxyError::MCP(mcp::Error::UpstreamError(e)) => return e.into_response(),
			this => this,
		};
		let grpc_status = is_grpc_request.then(|| proxy_error_to_grpc_status(&this, code));
		let mut rb = ::http::Response::builder().status(code);
		if matches!(
			&this,
			ProxyError::RateLimitExceeded { .. } | ProxyError::MCP(mcp::Error::RateLimited { .. })
		) {
			rb = rb.extension(RateLimitDenied);
		}

		// Apply per-error headers
		if let ProxyError::RateLimitExceeded {
			limit,
			remaining,
			reset_seconds,
		} = this
			&& let Some(hm) = rb.headers_mut()
		{
			http::x_headers::set_ratelimit_headers(hm, limit, remaining, reset_seconds);
			hm.insert(::http::header::RETRY_AFTER, reset_seconds.max(1).into());
		}
		if let ProxyError::MCP(mcp::Error::RateLimited { headers, .. }) = &this
			&& let Some(hm) = rb.headers_mut()
		{
			hm.extend(headers.as_ref().clone());
		}
		if let ProxyError::SubstrateIngressFailed(_, _, Some(reason)) = &this
			&& let Ok(value) = HeaderValue::try_from(reason.as_str())
			&& let Some(hm) = rb.headers_mut()
		{
			hm.insert("ate-error-reason", value);
		}

		// Add an authentication challenge for basic auth failures. Requests authenticating to the
		// gateway as a forward proxy are challenged with `Proxy-Authenticate` (paired with 407);
		// ordinary requests use `WWW-Authenticate` (paired with 401).
		if let ProxyError::BasicAuthenticationFailure(err) = &this {
			let auth_header = format!("Basic realm=\"{}\"", err.realm());
			let challenge = if err.is_proxy() {
				hyper::header::PROXY_AUTHENTICATE
			} else {
				hyper::header::WWW_AUTHENTICATE
			};
			if let Ok(hv) = HeaderValue::try_from(auth_header) {
				rb = rb.header(challenge, hv);
			}
		}

		// RFC 6750 §3 requires a bearer challenge on a 401. Add it before the gRPC response is built
		// so gRPC clients receive it too.
		if let ProxyError::JwtAuthenticationFailure(error) = &this
			&& code == StatusCode::UNAUTHORIZED
		{
			rb = rb.header(
				hyper::header::WWW_AUTHENTICATE,
				bearer_challenge(None, Some(error)),
			);
		}

		if let Some(grpc_status) = grpc_status {
			return rb
				.status(StatusCode::OK)
				.header(hyper::header::CONTENT_TYPE, "application/grpc")
				.header("grpc-status", i32::from(grpc_status).to_string())
				.header(
					"grpc-message",
					utf8_percent_encode(&msg, GRPC_MESSAGE_ENCODE_SET).to_string(),
				)
				.body(http::Body::empty())
				.unwrap();
		}

		// Headers set above (Retry-After, x-ratelimit-*, WWW-Authenticate) and the RateLimitDenied
		// extension are already on `rb`, so only the body and content type change here.
		if format == ErrorFormat::OpenAI
			&& this.openai_formattable(code)
			&& let Some(body) = openai_error_body(code, &msg)
		{
			return rb
				.header(hyper::header::CONTENT_TYPE, "application/json")
				.body(http::Body::from(body))
				.expect("OpenAI error response is valid");
		}

		if let ProxyError::BudgetExceeded(exceeded) = &this {
			let mut rb = rb.header(hyper::header::CONTENT_TYPE, "application/json");
			if let Some(retry_after) = exceeded.retry_after {
				rb = rb.header(hyper::header::RETRY_AFTER, retry_after.to_string());
			}
			return rb
				.body(http::Body::from(
					serde_json::json!({
						"error": {
							"message": msg,
							"type": "rate_limit_error",
							"code": "budget_exceeded",
						}
					})
					.to_string(),
				))
				.expect("budget exceeded response is valid");
		}

		if let ProxyError::McpAuthenticationFailure(inner, challenge) = &this
			&& code == StatusCode::UNAUTHORIZED
		{
			let token_error = match inner.as_ref() {
				ProxyError::JwtAuthenticationFailure(error) => Some(error),
				_ => None,
			};
			let www = bearer_challenge(Some(challenge.metadata_url()), token_error);
			if let Ok(hv) = HeaderValue::try_from(www) {
				rb = rb.header(hyper::header::WWW_AUTHENTICATE, hv);
			}
			let (error, description) = match inner.as_ref() {
				ProxyError::JwtAuthenticationFailure(error) => match invalid_token_description(error) {
					Some(description) => ("invalid_token", description),
					None if matches!(error, http::jwt::TokenError::Missing) => {
						("unauthorized", "JWT token required")
					},
					None => ("unauthorized", "MCP authentication failed"),
				},
				_ => ("unauthorized", "MCP authentication failed"),
			};
			return rb
				.header("content-type", "application/json")
				.body(http::Body::from(
					serde_json::json!({
						"error": error, "error_description": description,
					})
					.to_string(),
				))
				.unwrap();
		}
		if let ProxyError::MCP(e) = this
			&& let Some(body) = e.jsonrpc_error_body()
		{
			return rb
				.header("content-type", "application/json")
				.body(http::Body::from(body))
				.unwrap();
		}

		rb.header(hyper::header::CONTENT_TYPE, "text/plain")
			.body(http::Body::from(msg.into_owned()))
			.unwrap()
	}
}

fn bearer_challenge(
	resource_metadata: Option<&str>,
	error: Option<&http::jwt::TokenError>,
) -> String {
	let mut params = Vec::new();
	if let Some(url) = resource_metadata {
		params.push(format!("resource_metadata=\"{url}\""));
	}
	if let Some(description) = error.and_then(invalid_token_description) {
		params.push("error=\"invalid_token\"".to_string());
		params.push(format!("error_description=\"{description}\""));
	}
	if params.is_empty() {
		"Bearer".to_string()
	} else {
		format!("Bearer {}", params.join(", "))
	}
}

fn invalid_token_description(error: &http::jwt::TokenError) -> Option<&'static str> {
	use crate::http::jwt::TokenError;
	match error {
		TokenError::Invalid(error)
			if *error.kind() == jsonwebtoken::errors::ErrorKind::ExpiredSignature =>
		{
			Some("The bearer token has expired")
		},
		TokenError::Invalid(_)
		| TokenError::InvalidHeader(_)
		| TokenError::MissingKeyId
		| TokenError::UnknownKeyId(_) => Some("The bearer token is invalid"),
		TokenError::Missing | TokenError::CredentialRemoval(_) => None,
	}
}

impl From<ProxyError> for tonic::Status {
	fn from(error: ProxyError) -> Self {
		let code = proxy_error_to_grpc_status(&error, error.http_status());
		tonic::Status::new(code, error.to_string())
	}
}

fn external_upstream_message(error: &(dyn std::error::Error + 'static)) -> &'static str {
	let mut current = Some(error);
	while let Some(error) = current {
		if let Some(io_error) = error.downcast_ref::<std::io::Error>() {
			return match io_error.kind() {
				std::io::ErrorKind::ConnectionRefused => "connection refused",
				std::io::ErrorKind::ConnectionReset => "connection reset",
				std::io::ErrorKind::ConnectionAborted => "connection aborted",
				std::io::ErrorKind::TimedOut => "connection timed out",
				_ => "upstream connection failed",
			};
		}
		current = error.source();
	}
	"upstream call failed"
}

fn proxy_error_to_grpc_status(error: &ProxyError, http_status: StatusCode) -> Code {
	match error {
		// Gateway API requires invalid backend references to be HTTP 500 for HTTP
		// requests, but gRPC callers should see the backend as unavailable.
		ProxyError::NoValidBackends
		| ProxyError::ServiceNotFound
		| ProxyError::InvalidBackendType
		| ProxyError::BackendDoesNotExist => Code::Unavailable,
		// HTTP 200 with JSON-RPC error -> gRPC 503
		ProxyError::MCP(mcp::Error::RateLimited { .. }) => Code::Unavailable,
		_ => http_status_to_grpc_status(http_status),
	}
}

fn http_status_to_grpc_status(status: StatusCode) -> Code {
	// Keep in sync with the gRPC HTTP-to-status fallback table:
	// https://grpc.github.io/grpc/core/md_doc_http-grpc-status-mapping.html
	match status {
		StatusCode::OK => Code::Ok,
		StatusCode::BAD_REQUEST => Code::Internal,
		StatusCode::UNAUTHORIZED => Code::Unauthenticated,
		StatusCode::PROXY_AUTHENTICATION_REQUIRED => Code::Unauthenticated,
		StatusCode::FORBIDDEN => Code::PermissionDenied,
		// HTTP 404 maps to UNIMPLEMENTED, not gRPC NOT_FOUND.
		StatusCode::NOT_FOUND => Code::Unimplemented,
		StatusCode::TOO_MANY_REQUESTS
		| StatusCode::BAD_GATEWAY
		| StatusCode::SERVICE_UNAVAILABLE
		| StatusCode::GATEWAY_TIMEOUT => Code::Unavailable,
		_ => Code::Unknown,
	}
}

#[derive(Clone, Debug)]
pub struct WaypointService(pub Arc<Service>);

impl AsRef<Service> for WaypointService {
	fn as_ref(&self) -> &Service {
		self.0.as_ref()
	}
}

impl WaypointService {
	pub fn as_policy_ref(&self) -> PolicyTargetRef {
		PolicyTargetRef::Backend(BackendTargetRef::Service {
			hostname: self.0.hostname.as_str(),
			namespace: self.0.namespace.as_str(),
			port: None,
		})
	}
}

pub fn resolve_backend(
	b: &BackendReference,
	pi: &ProxyInputs,
) -> Result<BackendWithPolicies, ProxyError> {
	let backend = match b {
		BackendReference::Service { name, port } => {
			let svc = pi
				.stores
				.read_discovery()
				.services
				.get_by_namespaced_host(name)
				.ok_or(ProxyError::ServiceNotFound)?;
			Backend::Service(svc, *port).into()
		},
		BackendReference::Backend(name) => {
			let be = pi
				.stores
				.read_binds()
				.backend(name)
				.ok_or(ProxyError::ServiceNotFound)?;
			Arc::unwrap_or_clone(be)
		},
		BackendReference::InlineBackend(t) => Backend::Opaque(
			ResourceName::new(strng::format!("{}", t), strng::EMPTY),
			t.clone(),
		)
		.into(),
		BackendReference::Invalid => Backend::Invalid.into(),
	};
	Ok(backend)
}

pub fn resolve_simple_backend(
	b: &SimpleBackendReference,
	pi: &ProxyInputs,
) -> Result<SimpleBackendWithPolicies, ProxyError> {
	resolve_simple_backend_with_policies(b, pi)
}

pub fn resolve_tunnel_backend(
	b: &SimpleBackendReference,
	pi: &ProxyInputs,
) -> Result<BackendWithPolicies, ProxyError> {
	let reference = match b {
		SimpleBackendReference::Service { name, port } => BackendReference::Service {
			name: name.clone(),
			port: *port,
		},
		SimpleBackendReference::Backend(name) => BackendReference::Backend(name.clone()),
		SimpleBackendReference::InlineBackend(target) => {
			BackendReference::InlineBackend(target.clone())
		},
		SimpleBackendReference::Invalid => BackendReference::Invalid,
	};
	let backend = resolve_backend(&reference, pi)?;
	match &backend.backend {
		Backend::Service(_, _)
		| Backend::Opaque(_, _)
		| Backend::Aws(_, _)
		| Backend::Dynamic(_, _)
		| Backend::Invalid => Ok(backend),
		Backend::MCP(_, _) | Backend::AI(_, _) | Backend::LLMRouter(_, _) | Backend::Internal(_, _) => {
			Err(ProxyError::InvalidBackendType)
		},
	}
}

pub fn resolve_simple_backend_with_policies(
	b: &SimpleBackendReference,
	pi: &ProxyInputs,
) -> Result<SimpleBackendWithPolicies, ProxyError> {
	resolve_simple_backend_with_binds(b, pi, None)
}

/// Like resolve_simple_backend_with_policies, but uses `binds` if the caller already holds the lock.
pub fn resolve_simple_backend_with_binds(
	b: &SimpleBackendReference,
	pi: &ProxyInputs,
	binds: Option<&store::BindStore>,
) -> Result<SimpleBackendWithPolicies, ProxyError> {
	let (backend, inline_policies) = match b {
		SimpleBackendReference::Service { name, port } => {
			let svc = pi
				.stores
				.read_discovery()
				.services
				.get_by_namespaced_host(name)
				.ok_or(ProxyError::ServiceNotFound)?;
			(SimpleBackend::Service(svc, *port), Vec::default())
		},
		SimpleBackendReference::Backend(name) => {
			let be = match binds {
				Some(binds) => binds.backend(name),
				None => pi.stores.read_binds().backend(name),
			}
			.ok_or(ProxyError::ServiceNotFound)?;
			(
				SimpleBackend::try_from(be.backend.clone()).map_err(|_| ProxyError::InvalidBackendType)?,
				be.inline_policies.clone(),
			)
		},
		SimpleBackendReference::InlineBackend(t) => (
			SimpleBackend::Opaque(
				ResourceName::new(strng::format!("{}", t), strng::EMPTY),
				t.clone(),
			),
			Vec::default(),
		),
		SimpleBackendReference::Invalid => (SimpleBackend::Invalid, Vec::default()),
	};
	Ok(SimpleBackendWithPolicies {
		backend,
		inline_policies,
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn credential_removal_failure_is_not_an_authentication_challenge() {
		let response = ProxyError::JwtAuthenticationFailure(http::jwt::TokenError::CredentialRemoval(
			"failed to update URI".into(),
		))
		.into_response_with_grpc(false);
		assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
		assert!(
			!response
				.headers()
				.contains_key(hyper::header::WWW_AUTHENTICATE)
		);
	}

	#[test]
	fn grpc_jwt_failure_carries_authentication_challenge() {
		let response = ProxyError::JwtAuthenticationFailure(http::jwt::TokenError::Missing)
			.into_response_with_grpc(true);
		assert_eq!(
			response.headers().get("grpc-status").unwrap(),
			&i32::from(Code::Unauthenticated).to_string()
		);
		assert_eq!(
			response
				.headers()
				.get(hyper::header::WWW_AUTHENTICATE)
				.unwrap(),
			"Bearer"
		);
	}

	#[test]
	fn grpc_status_follows_the_gateway_grpc_mapping() {
		for (error, code) in [
			(
				ProxyError::DnsResolution {
					host: "example.com".into(),
					reason: anyhow::anyhow!("no such host"),
				},
				Code::Unavailable,
			),
			(ProxyError::NoHealthyEndpoints, Code::Unavailable),
			(ProxyError::UpstreamCallTimeout, Code::Unavailable),
			(ProxyError::NoValidBackends, Code::Unavailable),
			(ProxyError::ServiceNotFound, Code::Unavailable),
			(ProxyError::InvalidBackendType, Code::Unavailable),
			(ProxyError::BackendDoesNotExist, Code::Unavailable),
			(ProxyError::AuthorizationFailed, Code::PermissionDenied),
		] {
			let message = error.to_string();
			let status = tonic::Status::from(error);
			assert_eq!(status.code(), code, "{message}");
			assert_eq!(status.message(), message);
		}
	}

	#[test]
	fn substrate_ingress_reason_preserves_client_facing_statuses() {
		for (status, reason) in [
			(StatusCode::NOT_FOUND, ProxyResponseReason::NotFound),
			(StatusCode::UNAUTHORIZED, ProxyResponseReason::Authorization),
			(StatusCode::FORBIDDEN, ProxyResponseReason::Authorization),
			(
				StatusCode::TOO_MANY_REQUESTS,
				ProxyResponseReason::RateLimit,
			),
			(StatusCode::GATEWAY_TIMEOUT, ProxyResponseReason::Timeout),
		] {
			assert_eq!(
				ProxyError::SubstrateIngressFailed(status, String::new(), None,).as_reason(),
				reason
			);
		}
	}

	#[test]
	fn backend_auth_failure_status_depends_on_source() {
		let make_local_error = || {
			ProxyError::BackendAuthenticationFailed(http::auth::BackendAuthError::Local(anyhow::anyhow!(
				"local authentication failed"
			)))
		};
		let make_error = || {
			ProxyError::BackendAuthenticationFailed(http::auth::BackendAuthError::CredentialProvider(
				anyhow::anyhow!("credential provider failed"),
			))
		};

		assert_eq!(
			make_local_error().as_reason(),
			ProxyResponseReason::Internal
		);
		assert_eq!(
			make_local_error().into_response_with_grpc(false).status(),
			StatusCode::INTERNAL_SERVER_ERROR
		);
		let grpc_response = make_local_error().into_response_with_grpc(true);
		assert_eq!(grpc_response.status(), StatusCode::OK);
		assert_eq!(grpc_response.headers()["grpc-status"], "2");

		assert_eq!(
			make_error().as_reason(),
			ProxyResponseReason::UpstreamFailure
		);
		assert_eq!(
			make_error().into_response_with_grpc(false).status(),
			StatusCode::BAD_GATEWAY
		);
		let grpc_response = make_error().into_response_with_grpc(true);
		assert_eq!(grpc_response.status(), StatusCode::OK);
		assert_eq!(grpc_response.headers()["grpc-status"], "14");
	}

	fn assert_ai_error_mapping(
		make_error: impl Fn() -> ProxyError,
		expected_status: StatusCode,
		expected_reason: ProxyResponseReason,
	) {
		assert_eq!(make_error().as_reason(), expected_reason);
		assert_eq!(
			make_error().into_response_with_grpc(false).status(),
			expected_status
		);
	}

	#[test]
	fn ai_error_status_and_reason_depend_on_processing_phase() {
		assert_ai_error_mapping(
			|| ProxyError::AIRequest(llm::AIError::UnsupportedEncoding("snappy".into())),
			StatusCode::UNSUPPORTED_MEDIA_TYPE,
			ProxyResponseReason::InvalidRequest,
		);
		assert_ai_error_mapping(
			|| ProxyError::AIResponse(llm::AIError::UnsupportedEncoding("snappy".into())),
			StatusCode::BAD_GATEWAY,
			ProxyResponseReason::UpstreamFailure,
		);
		assert_ai_error_mapping(
			|| ProxyError::AIRequest(llm::AIError::UnsupportedConversion("request".into())),
			StatusCode::BAD_REQUEST,
			ProxyResponseReason::InvalidRequest,
		);
		assert_ai_error_mapping(
			|| ProxyError::AIResponse(llm::AIError::UnsupportedConversion("response".into())),
			StatusCode::BAD_GATEWAY,
			ProxyResponseReason::UpstreamFailure,
		);
		assert_ai_error_mapping(
			|| ProxyError::AIRequest(llm::AIError::MessageNotFound),
			StatusCode::BAD_REQUEST,
			ProxyResponseReason::InvalidRequest,
		);
		assert_ai_error_mapping(
			|| ProxyError::AIResponse(llm::AIError::MessageNotFound),
			StatusCode::INTERNAL_SERVER_ERROR,
			ProxyResponseReason::Internal,
		);
		assert_ai_error_mapping(
			|| ProxyError::AIRequest(llm::AIError::StreamingUnsupported),
			StatusCode::BAD_REQUEST,
			ProxyResponseReason::InvalidRequest,
		);
		assert_ai_error_mapping(
			|| ProxyError::AIResponse(llm::AIError::StreamingUnsupported),
			StatusCode::INTERNAL_SERVER_ERROR,
			ProxyResponseReason::Internal,
		);
		assert_ai_error_mapping(
			|| {
				ProxyError::AIResponse(llm::AIError::ResponseDecoding(axum_core::Error::new(
					std::io::Error::other("decode"),
				)))
			},
			StatusCode::BAD_GATEWAY,
			ProxyResponseReason::UpstreamFailure,
		);
		assert_ai_error_mapping(
			|| {
				ProxyError::AIResponse(llm::AIError::Encoding(axum_core::Error::new(
					std::io::Error::other("encode"),
				)))
			},
			StatusCode::INTERNAL_SERVER_ERROR,
			ProxyResponseReason::Internal,
		);
	}

	#[test]
	fn grpc_error_response_maps_http_status_to_grpc_status() {
		let response = ProxyError::NoHealthyEndpoints.into_response_with_grpc(true);

		assert_eq!(response.status(), StatusCode::OK);
		assert_eq!(
			response.headers().get(hyper::header::CONTENT_TYPE).unwrap(),
			"application/grpc"
		);
		assert_eq!(
			response.headers().get("grpc-status").unwrap(),
			&i32::from(Code::Unavailable).to_string()
		);
		assert_eq!(
			response.headers().get("grpc-message").unwrap(),
			"no%20backends%20available"
		);
	}

	#[test]
	fn http_error_response_keeps_http_status() {
		let response = ProxyError::NoHealthyEndpoints.into_response_with_grpc(false);

		assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
		assert_eq!(
			response.headers().get(hyper::header::CONTENT_TYPE).unwrap(),
			"text/plain"
		);
		assert!(response.headers().get("grpc-status").is_none());
	}

	#[test]
	fn grpc_error_response_uses_standard_fallback_mapping() {
		let not_found = ProxyError::RouteNotFound.into_response_with_grpc(true);
		let forbidden = ProxyError::AuthorizationFailed.into_response_with_grpc(true);

		assert_eq!(
			not_found.headers().get("grpc-status").unwrap(),
			&i32::from(Code::Unimplemented).to_string()
		);
		assert_eq!(
			forbidden.headers().get("grpc-status").unwrap(),
			&i32::from(Code::PermissionDenied).to_string()
		);
	}

	#[test]
	fn no_valid_backends_is_http_500_but_grpc_unavailable() {
		let http = ProxyError::NoValidBackends.into_response_with_grpc(false);
		let grpc = ProxyError::NoValidBackends.into_response_with_grpc(true);

		assert_eq!(http.status(), StatusCode::INTERNAL_SERVER_ERROR);
		assert!(http.headers().get("grpc-status").is_none());
		assert_eq!(grpc.status(), StatusCode::OK);
		assert_eq!(
			grpc.headers().get("grpc-status").unwrap(),
			&i32::from(Code::Unavailable).to_string()
		);
	}

	#[tokio::test]
	async fn error_responses_keep_details_internal() {
		use rmcp::model::RequestId;

		for grpc in [false, true] {
			for error in [
				ProxyError::ProcessingString("secret backend detail".into()),
				ProxyError::Processing(anyhow::anyhow!("secret backend detail")),
				ProxyError::Body(http::Error::new(std::io::Error::other(
					"secret backend detail",
				))),
				ProxyError::UpstreamTCPCallFailed(http::Error::new(std::io::Error::other(
					"secret backend detail",
				))),
				ProxyError::SubstrateIngressFailed(
					StatusCode::BAD_GATEWAY,
					"secret backend detail".into(),
					None,
				),
				ProxyError::SubstrateEgressDenied("secret backend detail".into()),
				ProxyError::MCP(mcp::Error::SendError(
					None,
					"secret backend detail".into(),
					false,
				)),
				ProxyError::MCP(mcp::Error::SendError(
					Some(RequestId::Number(7)),
					"secret backend detail".into(),
					false,
				)),
				ProxyError::MCP(mcp::Error::Unavailable(
					Some(RequestId::Number(7)),
					"secret backend detail".into(),
				)),
				ProxyError::MCP(mcp::Error::Authorization(
					RequestId::Number(7),
					"tool".into(),
					"secret backend detail".into(),
				)),
			] {
				assert!(error.to_string().contains("secret backend detail"));
				let external = error.external_message();
				assert!(!external.contains("secret"));
				let response = error.into_response_with_grpc(grpc);
				if grpc {
					assert_eq!(response.status(), StatusCode::OK);
					assert_eq!(
						response.headers()["grpc-message"],
						utf8_percent_encode(&external, GRPC_MESSAGE_ENCODE_SET).to_string()
					);
					assert!(http::read_resp_body(response).await.unwrap().is_empty());
				} else {
					assert!(response.status().is_client_error() || response.status().is_server_error());
					let json = response.headers()[hyper::header::CONTENT_TYPE] == "application/json";
					let body = http::read_resp_body(response).await.unwrap();
					if json {
						let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
						assert_eq!(body["jsonrpc"], "2.0");
						assert_eq!(body["id"], 7);
						assert_eq!(body["error"]["message"], external.as_ref());
						assert!(body["error"].get("data").is_none());
					} else {
						assert_eq!(body.as_ref(), external.as_bytes());
					}
				}
			}
		}
	}

	#[test]
	fn external_message_preserves_safe_io_error_kind() {
		let err = ProxyError::UpstreamTCPCallFailed(crate::http::Error::new(std::io::Error::from(
			std::io::ErrorKind::ConnectionRefused,
		)));

		assert_eq!(err.external_message(), "connection refused");
		assert!(err.to_string().contains("connection refused"));
	}
}

#[cfg(test)]
mod openai_error_tests {
	use super::*;
	use http_body_util::BodyExt;

	async fn json_body(response: Response) -> serde_json::Value {
		let bytes = response.into_body().collect().await.unwrap().to_bytes();
		serde_json::from_slice(&bytes).expect("body must be JSON")
	}

	fn assert_error(
		body: &serde_json::Value,
		expected_type: &str,
		expected_code: &str,
		expected_message: &str,
	) {
		assert_eq!(body["error"]["type"], expected_type, "{body}");
		assert_eq!(body["error"]["code"], expected_code, "{body}");
		assert_eq!(body["error"]["message"], expected_message, "{body}");
	}

	fn content_type(response: &Response) -> &str {
		response
			.headers()
			.get(hyper::header::CONTENT_TYPE)
			.unwrap()
			.to_str()
			.unwrap()
	}

	fn malformed_json_error() -> ProxyError {
		let err = serde_json::from_str::<serde_json::Value>("{").unwrap_err();
		ProxyError::AIRequest(llm::AIError::RequestParsing(
			llm::InputFormat::Detect(None),
			err,
		))
	}

	#[tokio::test]
	async fn jwt_401_is_json_and_keeps_challenge() {
		let response = ProxyError::JwtAuthenticationFailure(http::jwt::TokenError::Missing)
			.into_response_with_format(false, ErrorFormat::OpenAI);
		assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
		assert_eq!(content_type(&response), "application/json");
		assert_eq!(
			response
				.headers()
				.get(hyper::header::WWW_AUTHENTICATE)
				.unwrap(),
			"Bearer"
		);
		assert_error(
			&json_body(response).await,
			"invalid_request_error",
			"invalid_api_key",
			"authentication failed",
		);
	}

	#[tokio::test]
	async fn authorization_403_is_json() {
		let response =
			ProxyError::AuthorizationFailed.into_response_with_format(false, ErrorFormat::OpenAI);
		assert_eq!(response.status(), StatusCode::FORBIDDEN);
		assert_eq!(content_type(&response), "application/json");
		assert_error(
			&json_body(response).await,
			"permission_error",
			"authorization_failed",
			"authorization failed",
		);
	}

	#[tokio::test]
	async fn ext_authz_error_variant_follows_its_status() {
		let denied = ProxyError::ExternalAuthorizationFailed(None)
			.into_response_with_format(false, ErrorFormat::OpenAI);
		assert_eq!(denied.status(), StatusCode::FORBIDDEN);
		assert_eq!(content_type(&denied), "application/json");
		// A status with no OpenAI mapping falls back to the plaintext body.
		let other = ProxyError::ExternalAuthorizationFailed(Some(StatusCode::IM_A_TEAPOT))
			.into_response_with_format(false, ErrorFormat::OpenAI);
		assert_eq!(other.status(), StatusCode::IM_A_TEAPOT);
		assert_eq!(content_type(&other), "text/plain");
	}

	#[tokio::test]
	async fn local_rate_limit_429_is_json_and_keeps_headers() {
		let response = ProxyError::RateLimitExceeded {
			limit: 10,
			remaining: 0,
			reset_seconds: 7,
		}
		.into_response_with_format(false, ErrorFormat::OpenAI);
		assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
		assert_eq!(content_type(&response), "application/json");
		assert_eq!(
			response.headers().get(hyper::header::RETRY_AFTER).unwrap(),
			"7"
		);
		assert!(response.headers().contains_key("x-ratelimit-limit"));
		assert!(response.extensions().get::<RateLimitDenied>().is_some());
		assert_error(
			&json_body(response).await,
			"rate_limit_error",
			"rate_limit_exceeded",
			"rate limit exceeded",
		);
	}

	#[tokio::test]
	async fn concurrency_limit_429_is_json() {
		let response = ProxyError::ConcurrencyLimitExceeded {
			limit: 1,
			in_flight: 1,
		}
		.into_response_with_format(false, ErrorFormat::OpenAI);
		assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
		assert_eq!(content_type(&response), "application/json");
	}

	fn remote_rate_limit(raw_body: &[u8]) -> ProxyError {
		let mut headers = http::HeaderMap::new();
		headers.insert("retry-after", HeaderValue::from_static("3"));
		headers.insert("x-ratelimit-remaining", HeaderValue::from_static("0"));
		ProxyError::RemoteRateLimitExceeded {
			status: None,
			raw_body: raw_body.to_vec(),
			response_headers: Box::new(headers),
		}
	}

	#[tokio::test]
	async fn remote_rate_limit_without_body_is_json_and_keeps_headers() {
		let response = remote_rate_limit(b"").into_response_with_format(false, ErrorFormat::OpenAI);
		assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
		assert_eq!(content_type(&response), "application/json");
		assert_eq!(response.headers().get("retry-after").unwrap(), "3");
		assert_eq!(
			response.headers().get("x-ratelimit-remaining").unwrap(),
			"0"
		);
		assert!(response.extensions().get::<RateLimitDenied>().is_some());
		assert_error(
			&json_body(response).await,
			"rate_limit_error",
			"rate_limit_exceeded",
			"rate limit exceeded",
		);
	}

	#[tokio::test]
	async fn remote_rate_limit_custom_body_is_preserved() {
		let response =
			remote_rate_limit(b"custom").into_response_with_format(false, ErrorFormat::OpenAI);
		assert!(response.extensions().get::<RateLimitDenied>().is_some());
		let bytes = response.into_body().collect().await.unwrap().to_bytes();
		assert_eq!(&bytes[..], b"custom");
	}

	#[tokio::test]
	async fn timeouts_504_are_json() {
		for error in [ProxyError::UpstreamCallTimeout, ProxyError::RequestTimeout] {
			let response = error.into_response_with_format(false, ErrorFormat::OpenAI);
			assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
			assert_eq!(content_type(&response), "application/json");
			assert_error(
				&json_body(response).await,
				"timeout_error",
				"request_timeout",
				"request timeout",
			);
		}
	}

	#[tokio::test]
	async fn malformed_request_400_is_json() {
		let response = malformed_json_error().into_response_with_format(false, ErrorFormat::OpenAI);
		assert_eq!(response.status(), StatusCode::BAD_REQUEST);
		assert_eq!(content_type(&response), "application/json");
		let body = json_body(response).await;
		assert_eq!(body["error"]["type"], "invalid_request_error", "{body}");
		assert_eq!(body["error"]["code"], "invalid_request", "{body}");
		assert!(
			body["error"]["message"]
				.as_str()
				.unwrap()
				.contains("failed to parse"),
			"{body}"
		);
	}

	#[test]
	fn plaintext_is_the_default_for_every_case() {
		assert_eq!(ErrorFormat::default(), ErrorFormat::PlainText);
		let errors = || {
			vec![
				ProxyError::JwtAuthenticationFailure(http::jwt::TokenError::Missing),
				ProxyError::AuthorizationFailed,
				ProxyError::RateLimitExceeded {
					limit: 1,
					remaining: 0,
					reset_seconds: 1,
				},
				ProxyError::UpstreamCallTimeout,
				ProxyError::RequestTimeout,
				malformed_json_error(),
			]
		};
		for (plain, wrapper) in errors().into_iter().zip(errors()) {
			let a = plain.into_response_with_format(false, ErrorFormat::PlainText);
			let b = wrapper.into_response_with_grpc(false);
			assert_eq!(content_type(&a), "text/plain");
			assert_eq!(content_type(&b), "text/plain");
			assert_eq!(a.status(), b.status());
		}
	}

	#[test]
	fn unrelated_errors_stay_plaintext_under_openai() {
		let response =
			ProxyError::NoHealthyEndpoints.into_response_with_format(false, ErrorFormat::OpenAI);
		assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
		assert_eq!(content_type(&response), "text/plain");
	}

	#[test]
	fn grpc_requests_are_never_json() {
		let response =
			ProxyError::AuthorizationFailed.into_response_with_format(true, ErrorFormat::OpenAI);
		assert_eq!(response.headers()["grpc-status"], "7");
		assert_eq!(content_type(&response), "application/grpc");
	}
}
