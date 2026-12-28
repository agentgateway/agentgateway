use std::sync::Arc;

use http::HeaderMap;
use serde::Serialize;

use crate::cel::{ContextBuilder, Expression};
use crate::http::Response;
use crate::proxy::httpproxy::PolicyClient;
use crate::proxy::{ProxyError, dtrace};
use crate::telemetry::log::RequestLog;

pub trait HasExpressions: Send + Sync + 'static {
	/// Returns a list of expressions that are used in this policy.
	/// Any expressions used in the policy MUST be included here or they will be ignored.
	/// Policies that are also response policies MUST include the response-side expressions as well.
	fn expressions(&self) -> impl Iterator<Item = &Expression> {
		std::iter::empty()
	}
}

pub trait PolicyExpressions {
	fn register_expressions(&self, ctx: &mut ContextBuilder);
}

impl<T: RequestPolicyTrait> HasExpressions for T {
	fn expressions(&self) -> impl Iterator<Item = &Expression> {
		RequestPolicyTrait::expressions(self)
	}
}

/// Request policies are policies that run on the request side. These will run exactly once per request,
/// and are not repeated on retries.
/// Policies that need to do response-time processing will additionally be called on the response phase
/// through the ResponsePolicyTrait trait; the same policy struct will be used for both.
#[allow(async_fn_in_trait)]
pub trait RequestPolicyTrait: Send + Sync + 'static {
	async fn apply(
		&self,
		client: &PolicyClient,
		log: &mut RequestLog,
		req: &mut crate::http::Request,
	) -> Result<crate::http::PolicyResponse, ProxyError>;

	/// Returns a list of expressions that are used in this policy.
	/// Any expressions used in the policy MUST be included here or they will be ignored.
	/// Policies that are also response policies MUST include the response-side expressions as well.
	fn expressions(&self) -> impl Iterator<Item = &Expression> {
		std::iter::empty()
	}
}

/// Bridges request-only policies implemented against `agent_policy` into the gateway.
impl<T> RequestPolicyTrait for T
where
	T: agent_policy::RequestPolicy<ResponseState = std::convert::Infallible>,
	T::Error: Into<ProxyError>,
{
	async fn apply(
		&self,
		_client: &PolicyClient,
		_log: &mut RequestLog,
		req: &mut crate::http::Request,
	) -> Result<crate::http::PolicyResponse, ProxyError> {
		let ctx = agent_policy::PolicyContext::new(&crate::proxy::policy_host::GatewayCel);
		let action = agent_policy::RequestPolicy::apply(self, ctx, req)
			.await
			.map_err(Into::into)?;
		Ok(action.response)
	}

	fn expressions(&self) -> impl Iterator<Item = &Expression> {
		agent_policy::RequestPolicy::expressions(self)
	}
}

/// Response policies are policies that run on the response side. The vast majority of the time, these
/// are also request policies that have a response-time component, but it is possible to only be a response policy.
/// These are run exactly once per request, after all retry attempts.
#[allow(async_fn_in_trait)]
pub trait ResponsePolicyTrait: Send + Sync + 'static {
	async fn apply(
		&self,
		log: &mut RequestLog,
		resp: &mut crate::http::Response,
	) -> Result<crate::http::PolicyResponse, ProxyError>;
}

/// A backend policy is a policy that runs per-backend. These are similar to request policies except run on
/// each backend call. This could be a retry attempt or a policy call.
#[allow(async_fn_in_trait)]
pub trait BackendPolicyTrait: Send + Sync + 'static {
	async fn apply(
		&self,
		client: &PolicyClient,
		log: &mut Option<&mut RequestLog>,
		req: &mut crate::http::Request,
	) -> Result<crate::http::PolicyResponse, ProxyError>;

	/// Returns a list of expressions that are used in this policy.
	/// Any expressions used in the policy MUST be included here or they will be ignored.
	/// Policies that are also response policies MUST include the response-side expressions as well.
	fn expressions(&self) -> impl Iterator<Item = &Expression> {
		std::iter::empty()
	}
}

/// RequestPolicy is a wrapper around a request policy implementation to handle common construction
/// and usage around conditional policies, etc.
/// This is cheaply clone-able.
#[derive(Debug)]
pub struct RequestPolicy<T> {
	inner: RequestPolicyInner<T>,
	// Set when a less-specific policy with inheritance=Override has populated this field.
	// More-specific policies are still visited later in merge order, but must not replace this
	// policy once the field is locked.
	inheritance_locked: bool,
}

#[derive(Debug)]
enum RequestPolicyInner<T> {
	Empty,
	Single(PolicyWithCondition<T>),
	/// Multiple policies are run in order, and the first one that matches is used.
	/// In the future, we *may* support running all matches instead of the first.
	Multiple(Vec<PolicyWithCondition<T>>),
}

impl<T> Default for RequestPolicy<T> {
	fn default() -> Self {
		Self {
			inner: RequestPolicyInner::Empty,
			inheritance_locked: false,
		}
	}
}

impl<T> Clone for RequestPolicy<T> {
	fn clone(&self) -> Self {
		Self {
			inner: self.inner.clone(),
			inheritance_locked: self.inheritance_locked,
		}
	}
}

impl<T> Clone for RequestPolicyInner<T> {
	fn clone(&self) -> Self {
		match self {
			RequestPolicyInner::Empty => RequestPolicyInner::Empty,
			RequestPolicyInner::Single(inner) => RequestPolicyInner::Single(inner.clone()),
			RequestPolicyInner::Multiple(inners) => RequestPolicyInner::Multiple(inners.clone()),
		}
	}
}

#[derive(Debug, Serialize)]
pub struct PolicyWithCondition<T> {
	pub pol: Arc<T>,
	pub condition: Option<Arc<crate::cel::Expression>>,
}

impl<T> Clone for PolicyWithCondition<T> {
	fn clone(&self) -> Self {
		Self {
			pol: self.pol.clone(),
			condition: self.condition.clone(),
		}
	}
}

impl<T: Serialize> Serialize for RequestPolicy<T> {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: serde::Serializer,
	{
		match &self.inner {
			RequestPolicyInner::Empty => serializer.serialize_none(),
			RequestPolicyInner::Single(inner) if inner.condition.is_none() => {
				inner.pol.serialize(serializer)
			},
			RequestPolicyInner::Single(inner) => inner.serialize(serializer),
			RequestPolicyInner::Multiple(inners) => inners.serialize(serializer),
		}
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MergeOutcome {
	Replaced,
	Appended,
	Skipped,
}

impl<T> RequestPolicy<T> {
	pub fn single(pol: T) -> Self {
		Self {
			inner: RequestPolicyInner::Single(PolicyWithCondition {
				pol: Arc::new(pol),
				condition: None,
			}),
			inheritance_locked: false,
		}
	}

	pub fn single_arc(pol: Arc<T>) -> Self {
		Self {
			inner: RequestPolicyInner::Single(PolicyWithCondition {
				pol,
				condition: None,
			}),
			inheritance_locked: false,
		}
	}

	pub fn from_policy_inners<I>(policies: I) -> Self
	where
		I: IntoIterator<Item = PolicyWithCondition<T>>,
	{
		let policies = policies.into_iter().collect::<Vec<_>>();
		Self {
			inner: match policies.len() {
				0 => RequestPolicyInner::Empty,
				1 => RequestPolicyInner::Single(policies.into_iter().next().expect("len checked")),
				_ => RequestPolicyInner::Multiple(policies),
			},
			inheritance_locked: false,
		}
	}

	pub fn from_policies<I>(policies: I) -> Self
	where
		I: IntoIterator<Item = (T, Option<Arc<crate::cel::Expression>>)>,
	{
		Self::from_policy_inners(
			policies
				.into_iter()
				.map(|(pol, condition)| PolicyWithCondition {
					pol: Arc::new(pol),
					condition,
				}),
		)
	}

	pub fn into_policy_inners(self) -> Vec<PolicyWithCondition<T>> {
		match self.inner {
			RequestPolicyInner::Empty => Vec::new(),
			RequestPolicyInner::Single(inner) => vec![inner],
			RequestPolicyInner::Multiple(inners) => inners,
		}
	}

	pub fn iter(&self) -> impl Iterator<Item = &PolicyWithCondition<T>> {
		match &self.inner {
			RequestPolicyInner::Empty => [].as_slice(),
			RequestPolicyInner::Single(inner) => std::slice::from_ref(inner),
			RequestPolicyInner::Multiple(inners) => inners.as_slice(),
		}
		.iter()
	}

	pub fn is_empty(&self) -> bool {
		matches!(self.inner, RequestPolicyInner::Empty)
	}

	/// Selects the first matching policy without applying it.
	///
	/// This is for policies whose selected config must be turned into separate per-request state
	/// before it can run. ExtProc uses this to select an `ExtProc`, build an `ExtProcRequest`,
	/// and keep that request state for the response phase.
	pub fn select(&self, name: &'static str, req: &crate::http::Request) -> Option<Arc<T>> {
		let mut first = true;
		for pol in self.iter() {
			if let Some(cond) = &pol.condition {
				let exec = crate::cel::Executor::new_request(req);
				if !exec.eval_bool(cond.as_ref()) {
					dtrace::pol_result!(
						name,
						dtrace::Info,
						Skip,
						"condition not met, skipping policy"
					);
					first = false;
					continue;
				} else {
					dtrace::pol_result!(name, dtrace::Info, Apply, "condition met, applying policy");
				}
			};
			if !first {
				dtrace::pol_result!(name, dtrace::Info, Apply, "fallback met, applying policy");
			}
			return Some(pol.pol.clone());
		}
		None
	}

	pub(super) fn set_if_unset(&mut self, policy: &RequestPolicy<T>) -> MergeOutcome {
		if !self.is_empty() {
			return MergeOutcome::Skipped;
		}
		*self = policy.clone();
		MergeOutcome::Replaced
	}

	// Merge a policy field while respecting traffic policy inheritance.
	//
	// Route policy merging walks from less-specific attachment points to more-specific ones
	// (Gateway -> Listener -> Route -> RouteRule). Normally each later policy can replace the
	// current field value. When a policy sets inheritance=Override, that field value is copied and
	// locked so later, more-specific policies of the same field cannot replace it.
	pub(super) fn merge_with_inheritance(
		&mut self,
		policy: &RequestPolicy<T>,
		lock_inheritance: bool,
	) -> MergeOutcome {
		if self.inheritance_locked {
			return MergeOutcome::Skipped;
		}
		*self = policy.clone();
		self.inheritance_locked = lock_inheritance;
		MergeOutcome::Replaced
	}
}

impl<T: HasExpressions> RequestPolicy<T> {
	pub(crate) fn register_expressions(&self, ctx: &mut ContextBuilder) {
		for p in self.iter() {
			if let Some(c) = p.condition.as_ref() {
				ctx.register_expression(c)
			}
			for expr in p.pol.expressions() {
				ctx.register_expression(expr)
			}
		}
	}
}

impl<T: HasExpressions> PolicyExpressions for RequestPolicy<T> {
	fn register_expressions(&self, ctx: &mut ContextBuilder) {
		RequestPolicy::register_expressions(self, ctx);
	}
}

impl<T: RequestPolicyTrait> RequestPolicy<T> {
	/// apply_without_response runs the request policy for policy types that do NOT implement response
	/// policies.
	pub async fn apply_without_response(
		&self,
		name: &'static str,
		client: &PolicyClient,
		log: &mut RequestLog,
		req: &mut crate::http::Request,
		response_headers: &mut HeaderMap,
	) -> Result<(), ProxyError> {
		self
			.apply_internal(name, client, log, req, response_headers)
			.await
			.map(|_| ())
	}

	/// apply_selected runs the request policy and returns the policy that was run.
	pub async fn apply_selected(
		&self,
		name: &'static str,
		client: &PolicyClient,
		log: &mut RequestLog,
		req: &mut crate::http::Request,
		response_headers: &mut HeaderMap,
	) -> Result<Option<Arc<T>>, ProxyError> {
		self
			.apply_internal(name, client, log, req, response_headers)
			.await
	}

	async fn apply_internal(
		&self,
		name: &'static str,
		client: &PolicyClient,
		log: &mut RequestLog,
		req: &mut crate::http::Request,
		response_headers: &mut HeaderMap,
	) -> Result<Option<Arc<T>>, ProxyError> {
		let Some(pol) = self.select(name, req) else {
			return Ok(None);
		};

		let res = pol
			.apply(client, log, req)
			.await
			.map(|r| r.apply(response_headers));
		dtrace::snapshot!(Request, name, &req);
		// Return the policy, for response handling.
		// Conditions are ignored; we already evaluated them on the request side
		// We do not allow response-side conditions
		res.map(|_| Some(pol))
	}
}

impl<T: RequestPolicyTrait + ResponsePolicyTrait> RequestPolicy<T> {
	/// Apply applies request policies and returns back the ResponsePolicy to run the response side.
	pub async fn apply(
		&self,
		name: &'static str,
		client: &PolicyClient,
		log: &mut RequestLog,
		req: &mut crate::http::Request,
		response_headers: &mut HeaderMap,
	) -> Result<ResponsePolicy<T>, ProxyError> {
		self
			.apply_internal(name, client, log, req, response_headers)
			.await
			.map(ResponsePolicy::new)
	}

	/// select_response evaluates request-side conditions and returns the selected policy to run on the
	/// response path without applying it to the request.
	pub fn select_response(
		&self,
		name: &'static str,
		req: &crate::http::Request,
	) -> ResponsePolicy<T> {
		ResponsePolicy::new(self.select(name, req))
	}
}

#[must_use]
#[derive(Debug, Clone, Serialize)]
pub struct ResponsePolicy<T> {
	inner: Option<Arc<T>>,
}

impl<T> Default for ResponsePolicy<T> {
	fn default() -> Self {
		Self { inner: None }
	}
}

impl<T> ResponsePolicy<T> {
	pub fn new(inner: Option<Arc<T>>) -> Self {
		Self { inner }
	}
}

impl<T: ResponsePolicyTrait + BackendPolicyTrait> BackendPolicy<T> {
	pub fn as_response_policy(&self) -> ResponsePolicy<T> {
		ResponsePolicy::new(self.0.clone())
	}
}
impl<T: ResponsePolicyTrait> ResponsePolicy<T> {
	pub async fn apply(
		&self,
		name: &'static str,
		log: &mut RequestLog,
		resp: &mut Response,
		response_headers: &mut HeaderMap,
	) -> Result<(), ProxyError> {
		let Some(ref pol) = self.inner else {
			return Ok(());
		};
		let res = pol
			.apply(log, resp)
			.await
			.map(|r| r.apply(response_headers));
		dtrace::snapshot!(Response, name, log, &resp);
		res
	}

	pub fn set_if_unset(&mut self, pol: &Arc<T>) {
		if self.inner.is_none() {
			self.inner = Some(pol.clone());
		}
	}
}

#[derive(Debug, Clone, Serialize)]
pub struct BackendPolicy<T>(Option<Arc<T>>);

impl<T> Default for BackendPolicy<T> {
	fn default() -> Self {
		Self(None)
	}
}

impl<T> BackendPolicy<T> {
	pub fn from_arc(pol: Arc<T>) -> Self {
		Self(Some(pol))
	}

	pub fn into_arc(self) -> Option<Arc<T>> {
		self.0
	}

	pub fn as_ref(&self) -> Option<&Arc<T>> {
		self.0.as_ref()
	}

	pub fn or(self, other: Self) -> Self {
		BackendPolicy(self.0.or(other.0))
	}
}

impl<T: BackendPolicyTrait> BackendPolicy<T> {
	pub(super) fn set_if_unset(&mut self, pol: &Arc<T>) -> MergeOutcome {
		if self.0.is_none() {
			self.0 = Some(pol.clone());
			MergeOutcome::Replaced
		} else {
			MergeOutcome::Skipped
		}
	}

	pub async fn apply(
		&self,
		name: &'static str,
		client: &PolicyClient,
		log: &mut Option<&mut RequestLog>,
		req: &mut crate::http::Request,
		response_headers: &mut HeaderMap,
	) -> Result<ResponsePolicy<T>, ProxyError> {
		let Some(ref pol) = self.0 else {
			return Ok(ResponsePolicy::new(None));
		};

		let res = pol
			.apply(client, log, req)
			.await
			.map(|r| r.apply(response_headers));
		dtrace::snapshot!(Request, name, &req);
		res.map(|_| ResponsePolicy::new(Some(pol.clone())))
	}

	pub fn register_expressions(&self, ctx: &mut ContextBuilder) {
		if let Some(pol) = self.0.as_ref() {
			for expr in pol.expressions() {
				ctx.register_expression(expr)
			}
		}
	}
}
