use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::common::v1::any_value;

use super::*;

#[test]
fn encodes_requests() {
	let resource = opentelemetry_sdk::Resource::builder_empty()
		.with_attribute(KeyValue::new("service.name", "gw"))
		.build();
	let header = Header::new(&resource, "agentgateway.access");
	let records = (0..3)
		.map(|i| LogRecord {
			severity_text: format!("record-{i}"),
			..Default::default()
		})
		.collect::<Vec<_>>();

	let body = header.encode::<Logs>(records.clone(), true);
	assert_eq!(body[0], 0);
	assert_eq!(
		u32::from_be_bytes(body[1..5].try_into().unwrap()) as usize,
		body.len() - 5
	);
	let req = ExportLogsServiceRequest::decode(&body[5..]).unwrap();
	let rl = &req.resource_logs[0];
	let attr = &rl.resource.as_ref().unwrap().attributes[0];
	assert_eq!(attr.key, "service.name");
	assert_eq!(
		attr.value.as_ref().unwrap().value,
		Some(any_value::Value::StringValue("gw".to_string()))
	);
	let sl = &rl.scope_logs[0];
	assert_eq!(sl.scope.as_ref().unwrap().name, "agentgateway.access");
	assert_eq!(sl.log_records, records);

	// Byte limits count each record as its contribution to the encoded scope entry.
	let empty = ScopeLogs {
		scope: sl.scope.clone(),
		..Default::default()
	};
	assert_eq!(
		sl.encoded_len() - empty.encoded_len(),
		records.iter().map(record_size).sum::<usize>()
	);
}

fn response(status: u16, headers: &[(&str, &str)]) -> ::http::response::Parts {
	let mut builder = ::http::Response::builder().status(status);
	for (k, v) in headers {
		builder = builder.header(*k, *v);
	}
	builder.body(()).unwrap().into_parts().0
}

fn partial_success(rejected: i64) -> Vec<u8> {
	ExportResponse {
		partial_success: Some(PartialSuccess { rejected }),
	}
	.encode_to_vec()
}

#[test]
fn classifies_http_responses() {
	assert!(matches!(
		classify_http(&response(200, &[]), &partial_success(2), &[]),
		Outcome::Ok { rejected: 2 }
	));
	assert!(matches!(
		classify_http(&response(503, &[("retry-after", "2")]), &[], &[]),
		Outcome::Retry { after: Some(d), .. } if d == Duration::from_secs(2)
	));
	assert!(matches!(
		classify_http(&response(400, &[]), &[], &[]),
		Outcome::Fatal(_)
	));
	// Configured codes replace the defaults.
	let codes = [::http::StatusCode::INTERNAL_SERVER_ERROR];
	assert!(matches!(
		classify_http(&response(500, &[]), &[], &codes),
		Outcome::Retry { .. }
	));
	assert!(matches!(
		classify_http(&response(503, &[]), &[], &codes),
		Outcome::Fatal(_)
	));
}

#[test]
fn classifies_grpc_responses() {
	let mut body = vec![0, 0, 0, 0, 0];
	body.extend(partial_success(1));
	let trailers = response(200, &[("grpc-status", "0")]).headers;
	assert!(matches!(
		classify_grpc(&response(200, &[]), Some(&trailers), &body, &[]),
		Outcome::Ok { rejected: 1 }
	));
	assert!(matches!(
		classify_grpc(&response(200, &[("grpc-status", "14")]), None, &[], &[]),
		Outcome::Retry { .. }
	));
	// RESOURCE_EXHAUSTED without RetryInfo means the request was too large.
	assert!(matches!(
		classify_grpc(&response(200, &[("grpc-status", "8")]), None, &[], &[]),
		Outcome::Fatal(_)
	));
	// A response without gRPC status is classified by its HTTP status.
	assert!(matches!(
		classify_grpc(&response(503, &[]), None, &[], &[]),
		Outcome::Retry { .. }
	));
}
