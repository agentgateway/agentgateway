//! Batched OTLP export of access logs and spans, bounded by records and bytes, with retries.

use std::collections::VecDeque;
use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use bytes::{BufMut, Bytes, BytesMut};
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use http_body_util::BodyExt;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::InstrumentationScope as ProtoScope;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::resource::v1::Resource as ProtoResource;
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span};
use opentelemetry_proto::transform::common::tonic::ResourceAttributesWithSchema;
use opentelemetry_sdk::error::{OTelSdkError, OTelSdkResult};
use prost::Message;
use prost::encoding::{encoded_len_varint, key_len};
use tokio::sync::{Notify, oneshot};
use tokio::time::MissedTickBehavior;
use tracing::{debug, warn};

use crate::http::retry;
use crate::proxy::httpproxy::PolicyClient;
use crate::telemetry::metrics::{
	ExportOutcome, ExportRecordLabels, ExportRequestLabels, ExportResult, Metrics, TelemetrySignal,
};
use crate::types::agent::{
	BackendTrafficPolicy, RetryableBackend, SimpleBackendReference, TracingProtocol,
};
use crate::*;

/// Batching and queueing of OTLP exports.
#[apply(schema!)]
#[derive(Default)]
pub struct OtlpExport {
	/// Limits on a single export request.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub batch: Option<OtlpExportBatch>,
	/// Limits on records waiting or being exported. Records over these limits are dropped.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub queue: Option<OtlpExportQueue>,
	/// Maximum number of export requests in flight. Defaults to 1.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub concurrency: Option<NonZeroU32>,
}

#[apply(schema!)]
#[derive(Default)]
pub struct OtlpExportBatch {
	/// Maximum number of records in one export request. Defaults to 512.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub max_records: Option<NonZeroU32>,
	/// Maximum encoded size of one export request, in bytes. A single larger record is sent alone.
	/// Defaults to 4MiB.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub max_bytes: Option<NonZeroUsize>,
	/// Maximum time a record waits before a partial batch is sent. Defaults to 1s for logs and 5s
	/// for traces.
	#[serde(
		default,
		skip_serializing_if = "Option::is_none",
		with = "serde_dur_option"
	)]
	#[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
	pub interval: Option<Duration>,
}

#[apply(schema!)]
#[derive(Default)]
pub struct OtlpExportQueue {
	/// Maximum number of records waiting or being exported. Defaults to 65536.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub max_records: Option<NonZeroU32>,
	/// Maximum encoded size of records waiting or being exported, in bytes. Defaults to 64MiB.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub max_bytes: Option<NonZeroUsize>,
}

const DEFAULT_BATCH_RECORDS: usize = 512;
const DEFAULT_BATCH_BYTES: usize = 4 * 1024 * 1024;
const DEFAULT_QUEUE_RECORDS: usize = 65_536;
const DEFAULT_QUEUE_BYTES: usize = 64 * 1024 * 1024;
const DEFAULT_RETRY_ATTEMPTS: u8 = 3;
const DEFAULT_RETRY_BACKOFF: Duration = Duration::from_secs(1);
/// Allowance for the resource, scope and gRPC framing that wrap each batch's records.
const REQUEST_OVERHEAD: usize = 4 * 1024;
/// Upper bound on a server-requested retry delay (`Retry-After`, gRPC `RetryInfo`).
const MAX_SERVER_DELAY: Duration = Duration::from_secs(30);
/// Retryable HTTP statuses from the OTLP specification, used when the retry policy sets no codes.
const RETRYABLE_HTTP_CODES: [u16; 5] = [408, 429, 502, 503, 504];

#[derive(Debug, Clone, Copy)]
struct Limits {
	batch_records: usize,
	batch_bytes: usize,
	interval: Duration,
	queue_records: usize,
	queue_bytes: usize,
	concurrency: usize,
}

impl Limits {
	/// Unset fields fall back to the SDK batch processor environment variables (`OTEL_BLRP_*` for
	/// logs, `OTEL_BSP_*` for traces), then to the defaults.
	fn new(cfg: &OtlpExport, signal: TelemetrySignal) -> Self {
		let (prefix, default_interval) = match signal {
			TelemetrySignal::logs => ("OTEL_BLRP", Duration::from_secs(1)),
			TelemetrySignal::traces => ("OTEL_BSP", Duration::from_secs(5)),
		};
		let env = |name: &str| {
			std::env::var(format!("{prefix}_{name}"))
				.ok()
				.and_then(|v| v.parse::<u64>().ok())
				.filter(|v| *v > 0)
		};
		let batch = cfg.batch.clone().unwrap_or_default();
		let queue = cfg.queue.clone().unwrap_or_default();
		Limits {
			batch_records: batch
				.max_records
				.map(|v| v.get() as usize)
				.or_else(|| env("MAX_EXPORT_BATCH_SIZE").map(|v| v as usize))
				.unwrap_or(DEFAULT_BATCH_RECORDS),
			batch_bytes: batch
				.max_bytes
				.map(NonZeroUsize::get)
				.unwrap_or(DEFAULT_BATCH_BYTES)
				.saturating_sub(REQUEST_OVERHEAD),
			interval: batch
				.interval
				.or_else(|| env("SCHEDULE_DELAY").map(Duration::from_millis))
				.unwrap_or(default_interval)
				.max(Duration::from_millis(1)),
			queue_records: queue
				.max_records
				.map(|v| v.get() as usize)
				.or_else(|| env("MAX_QUEUE_SIZE").map(|v| v as usize))
				.unwrap_or(DEFAULT_QUEUE_RECORDS),
			queue_bytes: queue
				.max_bytes
				.map(NonZeroUsize::get)
				.unwrap_or(DEFAULT_QUEUE_BYTES),
			concurrency: cfg.concurrency.map(|v| v.get() as usize).unwrap_or(1),
		}
	}
}

/// An OTLP signal: its record type and the export request that carries a batch of records.
pub(crate) trait Signal: Send + Sync + 'static {
	type Record: Message + Send + 'static;
	const SIGNAL: TelemetrySignal;
	fn request(header: &Header, records: Vec<Self::Record>) -> impl Message;
}

pub(crate) struct Logs;

impl Signal for Logs {
	type Record = LogRecord;
	const SIGNAL: TelemetrySignal = TelemetrySignal::logs;

	fn request(header: &Header, records: Vec<LogRecord>) -> impl Message {
		ExportLogsServiceRequest {
			resource_logs: vec![ResourceLogs {
				resource: Some(header.resource.clone()),
				scope_logs: vec![ScopeLogs {
					scope: Some(header.scope.clone()),
					log_records: records,
					schema_url: String::new(),
				}],
				schema_url: header.schema_url.clone(),
			}],
		}
	}
}

pub(crate) struct Traces;

impl Signal for Traces {
	type Record = Span;
	const SIGNAL: TelemetrySignal = TelemetrySignal::traces;

	fn request(header: &Header, records: Vec<Span>) -> impl Message {
		ExportTraceServiceRequest {
			resource_spans: vec![ResourceSpans {
				resource: Some(header.resource.clone()),
				scope_spans: vec![ScopeSpans {
					scope: Some(header.scope.clone()),
					spans: records,
					schema_url: String::new(),
				}],
				schema_url: header.schema_url.clone(),
			}],
		}
	}
}

/// Export loops, including those of replaced configurations that are still sending their queues.
static EXPORTERS: Mutex<Vec<tokio::task::JoinHandle<()>>> = Mutex::new(Vec::new());

/// Waits up to `timeout` for every export loop to finish. Loops finish once their processor is
/// shut down or dropped and their queue is sent.
pub(crate) async fn wait_exporters(timeout: Duration) {
	let tasks = std::mem::take(&mut *EXPORTERS.lock().expect("mutex poisoned"));
	let _ = tokio::time::timeout(timeout, futures_util::future::join_all(tasks)).await;
}

/// Queues log records or spans and exports them in batches. `OtlpProcessor<Traces>` is also an
/// SDK span processor.
pub(crate) struct OtlpProcessor<S: Signal> {
	shared: Arc<Shared<S>>,
	shutdown: Mutex<Option<oneshot::Sender<mpsc::Sender<()>>>>,
}

impl<S: Signal> std::fmt::Debug for OtlpProcessor<S> {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("OtlpProcessor")
			.field("signal", &S::SIGNAL)
			.field("limits", &self.shared.limits)
			.finish()
	}
}

impl<S: Signal> OtlpProcessor<S> {
	pub(crate) fn new(
		client: PolicyClient,
		target: &RetryableBackend,
		protocol: TracingProtocol,
		path: &str,
		export: Option<&OtlpExport>,
		resource: &opentelemetry_sdk::Resource,
		runtime: tokio::runtime::Handle,
	) -> anyhow::Result<Self> {
		validate(target, protocol, path)?;
		let grpc = protocol == TracingProtocol::Grpc;
		let uri: ::http::Uri = match (grpc, S::SIGNAL) {
			(true, TelemetrySignal::logs) => {
				::http::Uri::from_static("/opentelemetry.proto.collector.logs.v1.LogsService/Export")
			},
			(true, TelemetrySignal::traces) => {
				::http::Uri::from_static("/opentelemetry.proto.collector.trace.v1.TraceService/Export")
			},
			(false, _) => path.parse()?,
		};
		let scope_name = match S::SIGNAL {
			TelemetrySignal::logs => "agentgateway.access",
			TelemetrySignal::traces => "agentgateway",
		};
		let env_signal = match S::SIGNAL {
			TelemetrySignal::logs => "LOGS",
			TelemetrySignal::traces => "TRACES",
		};
		let env = |name: &str| {
			std::env::var(format!("OTEL_EXPORTER_OTLP_{env_signal}_{name}"))
				.or_else(|_| std::env::var(format!("OTEL_EXPORTER_OTLP_{name}")))
				.ok()
		};
		let headers = env("HEADERS")
			.iter()
			.flat_map(|h| h.split(','))
			.filter_map(|kv| {
				let (k, v) = kv.split_once('=')?;
				let v = percent_encoding::percent_decode_str(v.trim()).decode_utf8_lossy();
				Some((
					::http::HeaderName::try_from(k.trim()).ok()?,
					::http::HeaderValue::try_from(v.as_ref()).ok()?,
				))
			})
			.collect();
		let mut policies = target.policies.policies().to_vec();
		if let Some(timeout) = env("TIMEOUT")
			.and_then(|v| v.parse::<u64>().ok())
			.map(Duration::from_millis)
		{
			match policies.iter_mut().find_map(|p| match p {
				BackendTrafficPolicy::HTTP(h) => Some(h),
				_ => None,
			}) {
				Some(h) => {
					h.request_timeout.get_or_insert(timeout);
				},
				None => policies.push(BackendTrafficPolicy::HTTP(crate::types::backend::HTTP {
					request_timeout: Some(timeout),
					..Default::default()
				})),
			}
		}
		let retry = target.policies.retry().cloned().unwrap_or_else(|| {
			Arc::new(retry::Policy {
				attempts: DEFAULT_RETRY_ATTEMPTS,
				backoff: Some(DEFAULT_RETRY_BACKOFF),
				codes: Box::new([]),
				precondition: None,
				condition: None,
			})
		});
		let metrics = client.inputs.metrics.clone();
		let shared = Arc::new(Shared {
			limits: Limits::new(export.unwrap_or(&OtlpExport::default()), S::SIGNAL),
			queue: Mutex::new(Queue::default()),
			wake: Notify::new(),
			flush: AtomicBool::new(false),
			closing: AtomicBool::new(false),
			header: Header::new(resource, scope_name),
			transport: Transport {
				client,
				target: target.target.as_ref().clone(),
				policies,
				headers,
				uri,
				grpc,
			},
			retry,
			metrics,
		});
		let (tx, rx) = oneshot::channel();
		let task = runtime.spawn(shared.clone().run(rx));
		let mut exporters = EXPORTERS.lock().expect("mutex poisoned");
		exporters.retain(|t| !t.is_finished());
		exporters.push(task);
		Ok(Self {
			shared,
			shutdown: Mutex::new(Some(tx)),
		})
	}

	pub(crate) fn enqueue(&self, record: S::Record) {
		self.shared.enqueue(record);
	}

	fn flush(&self) -> OTelSdkResult {
		self.shared.flush.store(true, Ordering::Relaxed);
		self.shared.wake.notify_one();
		Ok(())
	}

	/// Exports everything queued, waiting up to `timeout`. Records arriving afterwards are dropped.
	pub(crate) fn shutdown(&self, timeout: Duration) -> OTelSdkResult {
		let Some(tx) = self.shutdown.lock().expect("mutex poisoned").take() else {
			return Err(OTelSdkError::AlreadyShutdown);
		};
		let (done_tx, done_rx) = mpsc::channel();
		if tx.send(done_tx).is_err() {
			return Ok(());
		}
		match done_rx.recv_timeout(timeout) {
			Err(mpsc::RecvTimeoutError::Timeout) => Err(OTelSdkError::Timeout(timeout)),
			_ => Ok(()),
		}
	}
}

/// Checks OTLP export settings so an invalid config is refused when it is loaded.
pub(crate) fn validate(
	target: &RetryableBackend,
	protocol: TracingProtocol,
	path: &str,
) -> anyhow::Result<()> {
	if protocol == TracingProtocol::Http {
		if !path.starts_with('/') {
			anyhow::bail!("invalid OTLP path {path:?}: must start with /");
		}
		path
			.parse::<::http::Uri>()
			.map_err(|e| anyhow::anyhow!("invalid OTLP path {path:?}: {e}"))?;
	}
	if let Some(r) = target.policies.retry()
		&& (r.precondition.is_some() || r.condition.is_some())
	{
		anyhow::bail!("retry precondition and condition are not supported for OTLP export");
	}
	Ok(())
}

impl opentelemetry_sdk::trace::SpanProcessor for OtlpProcessor<Traces> {
	fn on_start(&self, _span: &mut opentelemetry_sdk::trace::Span, _cx: &opentelemetry::Context) {}

	fn on_end(&self, span: opentelemetry_sdk::trace::SpanData) {
		self.shared.enqueue(Span::from(span));
	}

	fn force_flush(&self) -> OTelSdkResult {
		self.flush()
	}

	fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
		self.shutdown(timeout)
	}
}

/// The resource and scope sent with every batch.
pub(crate) struct Header {
	resource: ProtoResource,
	schema_url: String,
	scope: ProtoScope,
}

impl Header {
	fn new(resource: &opentelemetry_sdk::Resource, scope_name: &str) -> Self {
		let attrs = ResourceAttributesWithSchema::from(resource);
		Self {
			resource: ProtoResource {
				attributes: attrs.attributes.0,
				dropped_attributes_count: 0,
				entity_refs: vec![],
			},
			schema_url: attrs.schema_url.unwrap_or_default(),
			scope: ProtoScope {
				name: scope_name.to_string(),
				..Default::default()
			},
		}
	}

	/// Encodes the export request for `records`, with the gRPC message prefix when `grpc` is set.
	fn encode<S: Signal>(&self, records: Vec<S::Record>, grpc: bool) -> Bytes {
		let req = S::request(self, records);
		let len = req.encoded_len();
		let mut buf = BytesMut::with_capacity(len + if grpc { 5 } else { 0 });
		if grpc {
			buf.put_u8(0);
			buf.put_u32(len as u32);
		}
		req
			.encode(&mut buf)
			.expect("BytesMut grows to fit the message");
		buf.freeze()
	}
}

/// Bytes a record adds to an export request: the message plus its field key and length.
fn record_size(record: &impl Message) -> usize {
	let len = record.encoded_len();
	key_len(2) + encoded_len_varint(len as u64) + len
}

/// Records counts and bytes cover both waiting records and records in an export, so memory
/// stays bounded while exports retry.
struct Queue<R> {
	/// Waiting records and their sizes from `record_size`.
	pending: VecDeque<(R, usize)>,
	pending_bytes: usize,
	records: usize,
	bytes: usize,
}

impl<R> Default for Queue<R> {
	fn default() -> Self {
		Self {
			pending: VecDeque::new(),
			pending_bytes: 0,
			records: 0,
			bytes: 0,
		}
	}
}

struct Batch<R> {
	records: Vec<R>,
	bytes: usize,
}

struct Shared<S: Signal> {
	limits: Limits,
	queue: Mutex<Queue<S::Record>>,
	wake: Notify,
	flush: AtomicBool,
	closing: AtomicBool,
	header: Header,
	transport: Transport,
	retry: Arc<retry::Policy>,
	metrics: Arc<Metrics>,
}

impl<S: Signal> Shared<S> {
	fn enqueue(&self, record: S::Record) {
		let len = record_size(&record);
		let dropped = {
			let mut q = self.queue.lock().expect("mutex poisoned");
			if self.closing.load(Ordering::Relaxed) {
				Some(ExportOutcome::shutdown)
			} else if q.records >= self.limits.queue_records || q.bytes + len > self.limits.queue_bytes {
				Some(ExportOutcome::queue_full)
			} else {
				q.pending.push_back((record, len));
				q.pending_bytes += len;
				q.records += 1;
				q.bytes += len;
				if q.pending.len() >= self.limits.batch_records
					|| q.pending_bytes >= self.limits.batch_bytes
				{
					self.wake.notify_one();
				}
				None
			}
		};
		if let Some(outcome) = dropped {
			debug!(signal=?S::SIGNAL, ?outcome, "dropped OTLP record");
			self.count(outcome, 1);
		}
	}

	/// Takes the next batch from the front of the queue: when a full batch is waiting, or any
	/// waiting records when `force` is set.
	fn take_batch(&self, force: bool) -> Option<Batch<S::Record>> {
		let mut q = self.queue.lock().expect("mutex poisoned");
		let full =
			q.pending.len() >= self.limits.batch_records || q.pending_bytes >= self.limits.batch_bytes;
		if q.pending.is_empty() || !(full || force) {
			return None;
		}
		let mut records = Vec::new();
		let mut bytes = 0;
		while let Some((_, size)) = q.pending.front() {
			if !records.is_empty()
				&& (records.len() >= self.limits.batch_records || bytes + size > self.limits.batch_bytes)
			{
				break;
			}
			bytes += size;
			records.extend(q.pending.pop_front().map(|(record, _)| record));
		}
		q.pending_bytes -= bytes;
		Some(Batch { records, bytes })
	}

	fn pending_is_empty(&self) -> bool {
		self
			.queue
			.lock()
			.expect("mutex poisoned")
			.pending
			.is_empty()
	}

	fn release(&self, records: usize, bytes: usize) {
		let mut q = self.queue.lock().expect("mutex poisoned");
		q.records -= records;
		q.bytes -= bytes;
	}

	fn count(&self, outcome: ExportOutcome, records: u64) {
		if records == 0 {
			return;
		}
		self
			.metrics
			.telemetry_export_records
			.get_or_create(&ExportRecordLabels {
				signal: S::SIGNAL,
				outcome,
			})
			.inc_by(records);
	}

	async fn run(self: Arc<Self>, mut shutdown: oneshot::Receiver<mpsc::Sender<()>>) {
		let mut inflight = FuturesUnordered::new();
		let mut tick = tokio::time::interval(self.limits.interval);
		tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
		tick.reset();
		let mut flush = false;
		let mut shutdown_open = true;
		let mut done = None;
		loop {
			if self.flush.swap(false, Ordering::Relaxed) {
				flush = true;
			}
			let closing = self.closing.load(Ordering::Relaxed);
			while inflight.len() < self.limits.concurrency {
				match self.take_batch(flush || closing) {
					Some(batch) => inflight.push(self.clone().export(batch)),
					None => {
						flush = false;
						break;
					},
				}
			}
			if closing && inflight.is_empty() && self.pending_is_empty() {
				break;
			}
			let has_slot = inflight.len() < self.limits.concurrency;
			tokio::select! {
				_ = self.wake.notified(), if has_slot => {},
				_ = tick.tick(), if has_slot => flush = true,
				Some(()) = inflight.next(), if !inflight.is_empty() => {},
				res = &mut shutdown, if shutdown_open => {
					shutdown_open = false;
					self.closing.store(true, Ordering::Relaxed);
					done = res.ok();
				},
			}
		}
		if let Some(done) = done {
			let _ = done.send(());
		}
	}

	async fn export(self: Arc<Self>, batch: Batch<S::Record>) {
		let Batch { records, bytes } = batch;
		let count = records.len();
		let body = self.header.encode::<S>(records, self.transport.grpc);
		let records = count as u64;
		let mut attempt = 0;
		loop {
			let outcome = self.transport.send(body.clone(), &self.retry.codes).await;
			let result = match outcome {
				Outcome::Ok { .. } => ExportResult::ok,
				Outcome::Retry { .. } => ExportResult::retry,
				Outcome::Fatal(_) => ExportResult::fatal,
			};
			self
				.metrics
				.telemetry_export_requests
				.get_or_create(&ExportRequestLabels {
					signal: S::SIGNAL,
					result,
				})
				.inc();
			match outcome {
				Outcome::Ok { rejected } => {
					let rejected = rejected.min(records);
					if rejected > 0 {
						debug!(signal=?S::SIGNAL, rejected, "OTLP export partially rejected");
					}
					self.count(ExportOutcome::exported, records - rejected);
					self.count(ExportOutcome::rejected, rejected);
					break;
				},
				Outcome::Fatal(reason) => {
					warn!(signal=?S::SIGNAL, records, "OTLP export failed: {reason}");
					self.count(ExportOutcome::non_retryable, records);
					break;
				},
				Outcome::Retry { after, reason } => {
					if attempt >= self.retry.attempts {
						warn!(signal=?S::SIGNAL, records, attempt, "OTLP export failed: {reason}");
						self.count(ExportOutcome::retries_exhausted, records);
						break;
					}
					attempt += 1;
					let delay = after
						.map(|d| d.min(MAX_SERVER_DELAY))
						.unwrap_or_default()
						.max(self.retry.backoff.unwrap_or_default());
					debug!(signal=?S::SIGNAL, records, attempt, ?delay, "retrying OTLP export: {reason}");
					tokio::time::sleep(delay).await;
				},
			}
		}
		self.release(count, bytes);
	}
}

enum Outcome {
	Ok {
		rejected: u64,
	},
	Retry {
		after: Option<Duration>,
		reason: String,
	},
	Fatal(String),
}

struct Transport {
	client: PolicyClient,
	target: SimpleBackendReference,
	policies: Vec<BackendTrafficPolicy>,
	/// Headers from `OTEL_EXPORTER_OTLP_*_HEADERS`.
	headers: ::http::HeaderMap,
	uri: ::http::Uri,
	grpc: bool,
}

impl Transport {
	async fn send(&self, body: Bytes, retry_codes: &[::http::StatusCode]) -> Outcome {
		let req = ::http::Request::builder()
			.method(::http::Method::POST)
			.uri(self.uri.clone());
		let req = if self.grpc {
			req
				.version(::http::Version::HTTP_2)
				.header(::http::header::CONTENT_TYPE, "application/grpc")
				.header(::http::header::TE, "trailers")
		} else {
			req.header(::http::header::CONTENT_TYPE, "application/x-protobuf")
		};
		let mut req = match req.body(crate::http::Body::from(body)) {
			Ok(req) => req,
			Err(e) => return Outcome::Fatal(e.to_string()),
		};
		req
			.headers_mut()
			.extend(self.headers.iter().map(|(k, v)| (k.clone(), v.clone())));
		let resp = match self
			.client
			.call_reference_with_policies_untraced(req, &self.target, &self.policies)
			.await
		{
			Ok(resp) => resp,
			Err(e) => {
				return Outcome::Retry {
					after: None,
					reason: e.to_string(),
				};
			},
		};
		let (mut parts, body) = resp.into_parts();
		parts.extensions.clear();
		let collected = match body.deadline() {
			Some(deadline) => tokio::time::timeout_at(deadline, body.collect())
				.await
				.unwrap_or_else(|e| Err(crate::http::Error::new(e))),
			None => body.collect().await,
		};
		let collected = match collected {
			Ok(collected) => collected,
			Err(e) => {
				return Outcome::Retry {
					after: None,
					reason: e.to_string(),
				};
			},
		};
		let trailers = collected.trailers().cloned();
		let body = collected.to_bytes();
		if self.grpc {
			classify_grpc(&parts, trailers.as_ref(), &body, retry_codes)
		} else {
			classify_http(&parts, &body, retry_codes)
		}
	}
}

fn classify_http(
	parts: &::http::response::Parts,
	body: &[u8],
	retry_codes: &[::http::StatusCode],
) -> Outcome {
	let status = parts.status;
	if status.is_success() {
		return Outcome::Ok {
			rejected: rejected_records(body),
		};
	}
	let retryable = if retry_codes.is_empty() {
		RETRYABLE_HTTP_CODES.contains(&status.as_u16())
	} else {
		retry_codes.contains(&status)
	};
	let reason = format!("HTTP status {status}");
	if retryable {
		let after = parts
			.headers
			.get(::http::header::RETRY_AFTER)
			.and_then(|v| v.to_str().ok())
			.and_then(|v| v.trim().parse::<u64>().ok())
			.map(Duration::from_secs);
		Outcome::Retry { after, reason }
	} else {
		Outcome::Fatal(reason)
	}
}

fn classify_grpc(
	parts: &::http::response::Parts,
	trailers: Option<&::http::HeaderMap>,
	body: &[u8],
	retry_codes: &[::http::StatusCode],
) -> Outcome {
	use tonic::Code;
	use tonic_types::StatusExt;

	let status = tonic::Status::from_header_map(&parts.headers)
		.or_else(|| trailers.and_then(tonic::Status::from_header_map));
	let Some(status) = status else {
		if parts.status.is_success() {
			return Outcome::Retry {
				after: None,
				reason: "response has no grpc-status".to_string(),
			};
		}
		return classify_http(parts, &[], retry_codes);
	};
	let reason = format!("gRPC status {:?}: {}", status.code(), status.message());
	let retry_delay = || {
		status
			.get_details_retry_info()
			.and_then(|info| info.retry_delay)
	};
	match status.code() {
		Code::Ok => Outcome::Ok {
			rejected: rejected_records(body.get(5..).unwrap_or_default()),
		},
		Code::Cancelled
		| Code::DeadlineExceeded
		| Code::Aborted
		| Code::OutOfRange
		| Code::Unavailable
		| Code::DataLoss => Outcome::Retry {
			after: retry_delay(),
			reason,
		},
		// Retryable only when the server says when to retry; otherwise the request was too large.
		Code::ResourceExhausted => match retry_delay() {
			Some(after) => Outcome::Retry {
				after: Some(after),
				reason,
			},
			None => Outcome::Fatal(reason),
		},
		_ => Outcome::Fatal(reason),
	}
}

/// `ExportLogsServiceResponse` and `ExportTraceServiceResponse` share this shape.
#[derive(Clone, PartialEq, prost::Message)]
struct ExportResponse {
	#[prost(message, optional, tag = "1")]
	partial_success: Option<PartialSuccess>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct PartialSuccess {
	#[prost(int64, tag = "1")]
	rejected: i64,
}

fn rejected_records(body: &[u8]) -> u64 {
	ExportResponse::decode(body)
		.ok()
		.and_then(|r| r.partial_success)
		.map(|p| p.rejected.max(0) as u64)
		.unwrap_or_default()
}

#[cfg(test)]
#[path = "otlp_tests.rs"]
mod tests;
