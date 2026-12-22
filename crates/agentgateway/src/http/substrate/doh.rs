use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hickory_resolver::net::{DnsError, NetError};
use hickory_resolver::proto::op::{Message, MessageType, OpCode, ResponseCode};
use hickory_resolver::proto::rr::DNSClass;

use super::{EgressActorResolution, egress};
use crate::http::{Body, Request, Response};
use crate::proxy::ProxyError;
use crate::proxy::httpproxy::PolicyClient;
use crate::transport::stream::Extension;
use crate::*;

const DNS_MESSAGE: &str = "application/dns-message";
const MAX_DNS_MESSAGE_SIZE: usize = 65_535;

pub(crate) async fn serve_doh(
	inputs: &Arc<ProxyInputs>,
	connection: &Extension,
	policy: &EgressActorResolution,
	mut req: Request,
) -> Result<Response, ProxyError> {
	let identity = policy
		.authorize_request(inputs, connection, &mut req)
		.await?;
	let client = PolicyClient::new(inputs.clone()).with_parent(&req);
	let query = request_message(req).await?;
	let question = query.queries.first().expect("validated DNS question");
	let hostname = question.name().to_utf8();
	let response = match egress::authorize_dns(&policy.target, &client, &identity, &hostname).await {
		Ok(()) => match inputs
			.upstream
			.dns_lookup(question.name().clone(), question.query_type())
			.await
		{
			Ok(mut response) => {
				response.metadata.id = 0;
				response.metadata.recursion_desired = query.metadata.recursion_desired;
				response.queries = query.queries.clone();
				response
			},
			Err(NetError::Dns(DnsError::NoRecordsFound(no_records))) => {
				let mut response = response_message(&query, no_records.response_code);
				if let Some(authorities) = no_records.authorities.as_deref() {
					response.add_authorities(authorities.iter().cloned());
				}
				response
			},
			Err(_) => response_message(&query, ResponseCode::ServFail),
		},
		Err(ProxyError::SubstrateEgressDenied(_)) => response_message(&query, ResponseCode::NXDomain),
		Err(error) => return Err(error),
	};
	dns_http_response(response)
}

async fn request_message(req: Request) -> Result<Message, ProxyError> {
	let bytes = match *req.method() {
		http::Method::GET => {
			let encoded = url::form_urlencoded::parse(req.uri().query().unwrap_or_default().as_bytes())
				.find_map(|(name, value)| (name == "dns").then_some(value.into_owned()))
				.ok_or(ProxyError::InvalidRequest)?;
			let bytes = URL_SAFE_NO_PAD
				.decode(encoded)
				.map_err(|_| ProxyError::InvalidRequest)?;
			if bytes.len() > MAX_DNS_MESSAGE_SIZE {
				return Err(ProxyError::InvalidRequest);
			}
			bytes
		},
		http::Method::POST
			if req
				.headers()
				.get(http::header::CONTENT_TYPE)
				.is_some_and(|value| {
					value
						.to_str()
						.is_ok_and(|value| value.eq_ignore_ascii_case(DNS_MESSAGE))
				}) =>
		{
			crate::http::read_body_with_limit(req.into_body(), MAX_DNS_MESSAGE_SIZE)
				.await
				.map_err(|_| ProxyError::InvalidRequest)?
				.to_vec()
		},
		_ => return Err(ProxyError::InvalidRequest),
	};
	let message = Message::from_vec(&bytes).map_err(|_| ProxyError::InvalidRequest)?;
	if message.metadata.id != 0
		|| message.metadata.message_type != MessageType::Query
		|| message.metadata.op_code != OpCode::Query
		|| message.queries.len() != 1
		|| message.queries[0].query_class() != DNSClass::IN
	{
		return Err(ProxyError::InvalidRequest);
	}
	Ok(message)
}

fn response_message(query: &Message, code: ResponseCode) -> Message {
	let mut response = Message::response(0, query.metadata.op_code);
	response.metadata.recursion_desired = query.metadata.recursion_desired;
	response.metadata.recursion_available = true;
	response.metadata.response_code = code;
	response.add_query(query.queries[0].clone());
	response
}

fn dns_http_response(message: Message) -> Result<Response, ProxyError> {
	let body = message
		.to_vec()
		.map_err(|error| ProxyError::Processing(error.into()))?;
	Ok(
		::http::Response::builder()
			.status(http::StatusCode::OK)
			.header(http::header::CONTENT_TYPE, DNS_MESSAGE)
			.body(Body::from(body))
			.expect("static DNS response is valid"),
	)
}

#[cfg(test)]
mod tests {
	use hickory_resolver::proto::op::Query;
	use hickory_resolver::proto::rr::{Name, RecordType};

	use super::*;

	#[tokio::test]
	async fn parses_rfc8484_get_and_post_requests() {
		let mut message = Message::query();
		message.metadata.id = 0;
		message.add_query(Query::query(
			Name::from_ascii("example.com.").unwrap(),
			RecordType::A,
		));
		let wire = message.to_vec().unwrap();
		let encoded = URL_SAFE_NO_PAD.encode(&wire);
		let get = ::http::Request::builder()
			.method(http::Method::GET)
			.uri(format!("/dns-query?dns={encoded}"))
			.body(Body::empty())
			.unwrap();
		let post = ::http::Request::builder()
			.method(http::Method::POST)
			.uri("/dns-query")
			.header(http::header::CONTENT_TYPE, DNS_MESSAGE)
			.body(Body::from(wire))
			.unwrap();
		assert_eq!(request_message(get).await.unwrap().queries, message.queries);
		assert_eq!(
			request_message(post).await.unwrap().queries,
			message.queries
		);
	}
}
