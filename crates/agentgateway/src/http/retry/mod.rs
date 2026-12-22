mod body;

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

pub use body::ReplayBody;
use bytes::Bytes;

use crate::cel::Expression;
use crate::http::{Body, Request, Response};
use crate::proxy::ProxyError;
use crate::store::HasExpressions;
use crate::*;

#[apply(schema!)]
#[cfg_attr(feature = "schema", schemars(rename = "RetryPolicy"))]
pub struct Policy {
	/// Maximum number of retries after the original request. `0` disables retries.
	#[serde(default = "default_attempts")]
	pub attempts: u8,
	/// Delay between retry attempts.
	#[serde(
		default,
		skip_serializing_if = "Option::is_none",
		with = "serde_dur_option"
	)]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub backoff: Option<Duration>,
	/// HTTP response status codes that should be retried. Defaults to none.
	#[serde(
		default,
		serialize_with = "ser_display_iter",
		deserialize_with = "de_codes"
	)]
	#[cfg_attr(feature = "schema", schemars(with = "Vec<std::num::NonZeroU16>"))]
	pub codes: Box<[http::StatusCode]>,
	/// CEL expression evaluated against the request before any attempt; when `false`,
	/// retries are disabled (only the initial attempt is made), e.g. `request.method == "GET"`.
	/// Retrying requires buffering the request body in memory for replay, so this lets us skip
	/// that cost when the request is known to be non-retriable (e.g. streaming or websockets).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub precondition: Option<Arc<Expression>>,
	/// CEL expression evaluated against each response to decide whether to retry. A response
	/// is retried when its status code is in `codes` *or* this expression evaluates to `true`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub condition: Option<Arc<Expression>>,
}

impl Policy {
	pub(crate) fn matches_request(&self, req: &http::Request) -> bool {
		if let Some(precondition) = &self.precondition
			&& !cel::Executor::new_request(req).eval_bool(precondition)
		{
			debug!("retry precondition not met, disabling retries");
			return false;
		}
		true
	}

	pub(crate) fn matches_response(
		&self,
		request: Option<&cel::RequestSnapshot>,
		response: &http::Response,
	) -> bool {
		self.codes.contains(&response.status())
			|| self.condition.as_ref().is_some_and(|condition| {
				cel::Executor::new_response(request, response).eval_bool(condition)
			})
	}
}

impl HasExpressions for Policy {
	/// Exposes the precondition/condition expressions so the proxy snapshots the
	/// request/response attributes they reference.
	fn expressions(&self) -> impl Iterator<Item = &Expression> {
		self
			.precondition
			.iter()
			.chain(self.condition.iter())
			.map(|e| e.as_ref())
	}
}

pub fn de_codes<'de: 'a, 'a, D>(deserializer: D) -> Result<Box<[http::StatusCode]>, D::Error>
where
	D: Deserializer<'de>,
{
	let raw = Vec::<u16>::deserialize(deserializer)?;
	let boxed = raw
		.into_iter()
		.map(|c| http::StatusCode::from_u16(c).map_err(serde::de::Error::custom))
		.collect::<Result<Vec<_>, _>>()?;
	Ok(boxed.into_boxed_slice())
}
fn default_attempts() -> u8 {
	1
}

/// Runs an HTTP policy callout (guardrails, webhooks, ext_authz) under its retry policy, calling
/// `attempt` once per attempt. The request body is buffered, so every attempt replays the same
/// bytes. Each attempt has its own request timeout. Retries nest with any route retry: a retried
/// route request re-runs its callouts, and each callout retries on its own.
pub(crate) async fn retry_callout<F, Fut>(
	req: crate::http::Request<Bytes>,
	pol: Option<&Policy>,
	mut attempt: F,
) -> Result<Response, ProxyError>
where
	F: FnMut(Request) -> Fut,
	Fut: Future<Output = Result<Response, ProxyError>>,
{
	let (head, body) = req.into_parts();
	let req = Request::from_parts(head, Body::from(body.clone()));
	let Some(pol) = pol.filter(|p| p.attempts > 0 && p.matches_request(&req)) else {
		return attempt(req).await;
	};
	let (head, _) = req.into_parts();
	let request = || Request::from_parts(head.clone(), Body::from(body.clone()));
	let snapshot = pol.condition.as_ref().map(|_| request().snapshot(false));
	let inspect_body = pol
		.condition
		.as_ref()
		.is_some_and(|c| c.attributes().contains(cel::Attributes::ResponseBody));
	let mut n = 0;
	loop {
		let mut res = attempt(request()).await;
		if n == pol.attempts || !should_retry(&mut res, pol, snapshot.as_ref(), inspect_body).await {
			return res;
		}
		n += 1;
		debug!(
			attempt = n,
			backoff = ?pol.backoff,
			"retrying callout, last result was {:?}",
			res.as_ref().map(|r| r.status())
		);
		if let Some(backoff) = pol.backoff {
			tokio::time::sleep(backoff).await;
		}
	}
}

/// Status codes are checked before the body is read, and the body is inspected only when the
/// CEL condition needs it. A body over the buffer limit is still returned intact.
async fn should_retry(
	res: &mut Result<Response, ProxyError>,
	pol: &Policy,
	snapshot: Option<&cel::RequestSnapshot>,
	inspect_body: bool,
) -> bool {
	let resp = match res {
		Ok(resp) => resp,
		Err(e) => return e.is_retryable(),
	};
	if pol.codes.contains(&resp.status()) {
		return true;
	}
	if inspect_body {
		resp.body_mut().require_inspection();
		if let Err(e) = crate::http::inspect_response_body(resp).await {
			debug!("failed to read callout response for retry: {e}");
		}
	}
	pol.matches_response(snapshot, resp)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_pre_and_post_conditions() {
		let pol: Policy = serde_json::from_value(serde_json::json!({
			"attempts": 3,
			"codes": [503],
			"precondition": "request.method == \"GET\"",
			"condition": "response.headers[\"x-req-failed\"] != \"\"",
		}))
		.unwrap();
		assert_eq!(pol.attempts, 3);
		assert_eq!(
			pol.precondition.as_ref().unwrap().original_expression,
			"request.method == \"GET\""
		);
		assert_eq!(
			pol.condition.as_ref().unwrap().original_expression,
			"response.headers[\"x-req-failed\"] != \"\""
		);
	}

	#[test]
	fn conditions_default_to_none() {
		let pol: Policy = serde_json::from_value(serde_json::json!({
			"attempts": 1,
			"codes": [500],
		}))
		.unwrap();
		assert!(pol.precondition.is_none());
		assert!(pol.condition.is_none());
	}

	#[test]
	fn expressions_exposes_both_conditions() {
		let pol: Policy = serde_json::from_value(serde_json::json!({
			"attempts": 2,
			"codes": [],
			"precondition": "request.method == \"GET\"",
			"condition": "response.code == 200",
		}))
		.unwrap();
		assert_eq!(pol.expressions().count(), 2);
	}
}

#[cfg(test)]
mod callout_tests {
	use std::sync::{Arc, Mutex};

	use super::*;

	fn policy(attempts: u8, codes: &[u16], condition: Option<&str>) -> Policy {
		Policy {
			attempts,
			backoff: None,
			codes: codes
				.iter()
				.map(|c| ::http::StatusCode::from_u16(*c).unwrap())
				.collect(),
			precondition: None,
			condition: condition.map(|e| Arc::new(cel::Expression::new_strict(e).unwrap())),
		}
	}

	fn request() -> crate::http::Request<Bytes> {
		crate::http::Request::builder()
			.method("POST")
			.uri("http://callout.example/check")
			.body(Bytes::from_static(b"payload"))
			.unwrap()
	}

	fn status(code: u16) -> Result<Response, ProxyError> {
		Ok(
			::http::Response::builder()
				.status(code)
				.body(Body::empty())
				.unwrap(),
		)
	}

	fn json(code: u16, body: &'static str) -> Result<Response, ProxyError> {
		Ok(
			::http::Response::builder()
				.status(code)
				.body(Body::from(body))
				.unwrap(),
		)
	}

	async fn body_of(res: Result<Response, ProxyError>) -> Bytes {
		crate::http::read_body_with_limit(res.unwrap().into_body(), 1024)
			.await
			.unwrap()
	}

	/// Runs a callout against a fake backend answering with `results` in order.
	/// Returns the outcome and the body of every attempt.
	async fn run(
		pol: Policy,
		results: Vec<Result<Response, ProxyError>>,
	) -> (Result<Response, ProxyError>, Vec<Bytes>) {
		let results = Mutex::new(results.into_iter());
		let sent = Mutex::new(Vec::new());
		let res = retry_callout(request(), Some(&pol), |req| {
			let next = results
				.lock()
				.unwrap()
				.next()
				.expect("unexpected extra attempt");
			let sent = &sent;
			async move {
				let body = crate::http::read_body_with_limit(req.into_body(), 1024)
					.await
					.unwrap();
				sent.lock().unwrap().push(body);
				next
			}
		})
		.await;
		(res, sent.into_inner().unwrap())
	}

	#[tokio::test]
	async fn retries_listed_codes_and_connection_errors_only() {
		// (callout results, final status or None for an error, attempts made)
		type Case = (Vec<Result<Response, ProxyError>>, Option<u16>, usize);
		let cases: Vec<Case> = vec![
			(vec![status(503), status(200)], Some(200), 2),
			(
				vec![Err(ProxyError::UpstreamCallTimeout), status(200)],
				Some(200),
				2,
			),
			(vec![status(400)], Some(400), 1),
			(vec![Err(ProxyError::InvalidRequest)], None, 1),
			// Retries exhausted: the last response is returned as is.
			(vec![status(503), status(503), status(503)], Some(503), 3),
		];
		for (results, want, calls) in cases {
			let (res, sent) = run(policy(2, &[503], None), results).await;
			assert_eq!(res.as_ref().ok().map(|r| r.status().as_u16()), want);
			assert_eq!(sent.len(), calls);
			assert!(
				sent.iter().all(|b| b == "payload"),
				"every attempt resends the body"
			);
		}
	}

	#[tokio::test]
	#[allow(
		clippy::disallowed_methods,
		reason = "checks that external extensions are preserved"
	)]
	async fn retries_restore_the_original_context_after_an_attempt_consumes_it() {
		let mut req = request();
		req.ctx.basic_auth = Some(Box::new(crate::http::basicauth::Claims {
			username: "alice".into(),
		}));
		req.extensions_mut().insert(42u32);
		let policy = policy(1, &[], Some("basicAuth.username == 'alice'"));
		let mut attempts = 0;
		retry_callout(req, Some(&policy), |mut req| {
			attempts += 1;
			assert_eq!(
				req.ctx.basic_auth.take().unwrap().username.as_str(),
				"alice"
			);
			assert_eq!(req.extensions_mut().remove::<u32>(), Some(42));
			std::future::ready(status(200))
		})
		.await
		.unwrap();
		assert_eq!(attempts, 2);
	}

	#[tokio::test]
	async fn condition_reads_response_body() {
		let pol = policy(1, &[], Some("json(response.body).error.retryable"));
		let (res, sent) = run(
			pol,
			vec![
				json(200, r#"{"error":{"retryable":true}}"#),
				json(200, r#"{"error":{"retryable":false}}"#),
			],
		)
		.await;
		assert_eq!(sent.len(), 2);
		assert_eq!(body_of(res).await, r#"{"error":{"retryable":false}}"#);
	}

	#[tokio::test]
	async fn policy_client_retries_callout() {
		use wiremock::matchers::method;
		use wiremock::{Mock, MockServer, ResponseTemplate};

		use crate::types::agent::{Backend, ResourceName, RetryableBackendPolicies, Target};

		let server = MockServer::start().await;
		Mock::given(method("POST"))
			.respond_with(ResponseTemplate::new(503))
			.up_to_n_times(1)
			.mount(&server)
			.await;
		Mock::given(method("POST"))
			.respond_with(ResponseTemplate::new(200).set_body_string("ok"))
			.mount(&server)
			.await;

		let client = crate::test_helpers::policy_client();
		let backend = Backend::Opaque(
			ResourceName::new(strng::literal!("callout"), strng::literal!("")),
			Target::Address(*server.address()),
		);
		let pols = RetryableBackendPolicies::new(vec![], Some(Arc::new(policy(1, &[503], None))));
		let res = pols.call(&client, backend, request()).await;
		assert_eq!(body_of(res).await, "ok");
		let received = server.received_requests().await.unwrap();
		assert_eq!(received.len(), 2);
		assert!(received.iter().all(|r| r.body == b"payload"));
	}
}
