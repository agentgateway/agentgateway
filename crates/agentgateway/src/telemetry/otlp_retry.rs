//! Retry handling for OTLP access-log export. The HTTP exporter uses opentelemetry-otlp's
//! built-in retry; the custom gRPC exporter uses the loop here, which mirrors the OTLP spec.

use std::future::Future;
use std::time::Duration;

use rand::RngExt;
use tonic_types::StatusExt;

use crate::types::frontend::OtlpRetryConfig;

/// Cap on server-provided throttle delays used for backoff, mirroring opentelemetry-otlp.
const MAX_THROTTLE_DURATION: Duration = Duration::from_secs(30);
/// Cap on RetryInfo delays, mirroring opentelemetry-otlp's gRPC classifier.
const MAX_RETRY_INFO_DURATION: Duration = Duration::from_secs(600);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExportRetrySettings {
	pub max_retries: usize,
	pub initial_delay: Duration,
	pub max_delay: Duration,
	pub max_jitter: Duration,
	pub timeout: Duration,
}

impl Default for ExportRetrySettings {
	fn default() -> Self {
		// Matches opentelemetry_otlp::RetryPolicy::recommended() and the 10s export timeout.
		Self {
			max_retries: 3,
			initial_delay: Duration::from_millis(100),
			max_delay: Duration::from_millis(1600),
			max_jitter: Duration::from_millis(100),
			timeout: Duration::from_secs(10),
		}
	}
}

impl ExportRetrySettings {
	pub fn from_config(retry: Option<&OtlpRetryConfig>, timeout: Option<Duration>) -> Self {
		let mut settings = Self::default();
		if let Some(retry) = retry {
			if let Some(max_retries) = retry.max_retries {
				settings.max_retries = max_retries as usize;
			}
			if let Some(initial_delay) = retry.initial_delay {
				settings.initial_delay = initial_delay;
			}
			if let Some(max_delay) = retry.max_delay {
				settings.max_delay = max_delay;
			}
		}
		if let Some(timeout) = timeout {
			settings.timeout = timeout;
		}
		settings
	}

	pub fn to_otlp_retry_policy(self) -> opentelemetry_otlp::RetryPolicy {
		opentelemetry_otlp::RetryPolicy::default()
			.with_max_retries(self.max_retries)
			.with_initial_delay(self.initial_delay)
			.with_max_delay(self.max_delay)
			.with_max_jitter(self.max_jitter)
	}
}

/// Outcome of a failed export attempt.
#[derive(Debug)]
pub enum AttemptFailure {
	/// Retry with exponential backoff.
	Retryable(String),
	/// Retry after at least the server-provided delay.
	Throttled(Duration, String),
	/// Do not retry.
	NonRetryable(String),
}

impl AttemptFailure {
	fn message(&self) -> String {
		match self {
			Self::Retryable(msg) | Self::Throttled(_, msg) | Self::NonRetryable(msg) => msg.clone(),
		}
	}
}

/// Classifies a gRPC export failure per the OTLP specification.
pub fn classify_grpc_status(status: &tonic::Status) -> AttemptFailure {
	let message = status.message().to_string();
	let retry_delay = status
		.get_details_retry_info()
		.and_then(|info| info.retry_delay);
	match status.code() {
		tonic::Code::ResourceExhausted => match retry_delay {
			Some(delay) => AttemptFailure::Throttled(delay.min(MAX_RETRY_INFO_DURATION), message),
			None => AttemptFailure::NonRetryable(message),
		},
		tonic::Code::Unavailable => match retry_delay.filter(|d| !d.is_zero()) {
			Some(delay) => AttemptFailure::Throttled(delay.min(MAX_RETRY_INFO_DURATION), message),
			None => AttemptFailure::Retryable(message),
		},
		tonic::Code::Cancelled
		| tonic::Code::DeadlineExceeded
		| tonic::Code::Aborted
		| tonic::Code::OutOfRange
		| tonic::Code::DataLoss => AttemptFailure::Retryable(message),
		_ => AttemptFailure::NonRetryable(message),
	}
}

/// Runs `op` with exponential backoff, jitter, and server throttle hints.
/// `op` applies the per-attempt timeout itself.
pub async fn retry_export<F, Fut>(settings: &ExportRetrySettings, mut op: F) -> Result<(), String>
where
	F: FnMut() -> Fut,
	Fut: Future<Output = Result<(), AttemptFailure>>,
{
	let mut delay = settings.initial_delay;
	let mut cap = settings.max_delay;
	for attempt in 0..=settings.max_retries {
		let Err(failure) = op().await else {
			return Ok(());
		};
		if matches!(failure, AttemptFailure::NonRetryable(_)) || attempt == settings.max_retries {
			return Err(failure.message());
		}
		if let AttemptFailure::Throttled(server_delay, _) = &failure {
			let server_delay = (*server_delay).min(MAX_THROTTLE_DURATION);
			delay = delay.max(server_delay);
			cap = cap.max(server_delay);
		}
		let jitter = if settings.max_jitter.is_zero() {
			Duration::ZERO
		} else {
			Duration::from_millis(rand::rng().random_range(0..=settings.max_jitter.as_millis() as u64))
		};
		let wait = delay + jitter;
		if !wait.is_zero() {
			tokio::time::sleep(wait).await;
		}
		delay = (delay * 2).min(cap);
	}
	unreachable!("loop always returns on the final attempt")
}

#[cfg(test)]
mod tests {
	use std::sync::atomic::{AtomicUsize, Ordering};

	use super::*;

	fn settings() -> ExportRetrySettings {
		ExportRetrySettings {
			max_jitter: Duration::ZERO,
			..Default::default()
		}
	}

	#[test]
	fn defaults_match_library_recommended() {
		let s = ExportRetrySettings::default();
		assert_eq!(s.max_retries, 3);
		assert_eq!(s.initial_delay, Duration::from_millis(100));
		assert_eq!(s.max_delay, Duration::from_millis(1600));
		assert_eq!(s.max_jitter, Duration::from_millis(100));
		assert_eq!(s.timeout, Duration::from_secs(10));
	}

	#[test]
	fn from_config_overrides_only_set_fields() {
		let cfg = OtlpRetryConfig {
			max_retries: Some(10),
			initial_delay: None,
			max_delay: Some(Duration::from_secs(30)),
		};
		let s = ExportRetrySettings::from_config(Some(&cfg), Some(Duration::from_secs(300)));
		assert_eq!(s.max_retries, 10);
		assert_eq!(s.initial_delay, Duration::from_millis(100));
		assert_eq!(s.max_delay, Duration::from_secs(30));
		assert_eq!(s.timeout, Duration::from_secs(300));
		assert_eq!(
			ExportRetrySettings::from_config(None, None),
			ExportRetrySettings::default()
		);
	}

	#[test]
	fn classification_retryable_codes() {
		for code in [
			tonic::Code::Unavailable,
			tonic::Code::Cancelled,
			tonic::Code::DeadlineExceeded,
			tonic::Code::Aborted,
			tonic::Code::OutOfRange,
			tonic::Code::DataLoss,
		] {
			assert!(
				matches!(
					classify_grpc_status(&tonic::Status::new(code, "x")),
					AttemptFailure::Retryable(_)
				),
				"{code:?} should be retryable"
			);
		}
	}

	#[test]
	fn classification_non_retryable_codes() {
		for code in [
			tonic::Code::Unknown,
			tonic::Code::InvalidArgument,
			tonic::Code::NotFound,
			tonic::Code::AlreadyExists,
			tonic::Code::PermissionDenied,
			tonic::Code::FailedPrecondition,
			tonic::Code::Unimplemented,
			tonic::Code::Internal,
			tonic::Code::Unauthenticated,
			tonic::Code::ResourceExhausted, // without RetryInfo
		] {
			assert!(
				matches!(
					classify_grpc_status(&tonic::Status::new(code, "x")),
					AttemptFailure::NonRetryable(_)
				),
				"{code:?} should be non-retryable"
			);
		}
	}

	#[test]
	fn resource_exhausted_with_retry_info_is_throttled() {
		let status = tonic::Status::with_error_details(
			tonic::Code::ResourceExhausted,
			"slow down",
			tonic_types::ErrorDetails::with_retry_info(Some(Duration::from_secs(2))),
		);
		match classify_grpc_status(&status) {
			AttemptFailure::Throttled(delay, _) => assert_eq!(delay, Duration::from_secs(2)),
			other => panic!("expected throttled, got {other:?}"),
		}
	}

	#[test]
	fn unavailable_with_retry_info_is_throttled_and_capped() {
		let status = tonic::Status::with_error_details(
			tonic::Code::Unavailable,
			"slow down",
			tonic_types::ErrorDetails::with_retry_info(Some(Duration::from_secs(3600))),
		);
		match classify_grpc_status(&status) {
			AttemptFailure::Throttled(delay, _) => assert_eq!(delay, Duration::from_secs(600)),
			other => panic!("expected throttled, got {other:?}"),
		}
	}

	#[tokio::test(start_paused = true)]
	async fn retries_until_success_with_backoff() {
		let attempts = AtomicUsize::new(0);
		let start = tokio::time::Instant::now();
		let result = retry_export(&settings(), || {
			let n = attempts.fetch_add(1, Ordering::SeqCst);
			async move {
				if n < 2 {
					Err(AttemptFailure::Retryable("unavailable".into()))
				} else {
					Ok(())
				}
			}
		})
		.await;
		assert!(result.is_ok());
		assert_eq!(attempts.load(Ordering::SeqCst), 3);
		// 100ms + 200ms backoff, no jitter.
		assert_eq!(start.elapsed(), Duration::from_millis(300));
	}

	#[tokio::test(start_paused = true)]
	async fn exhausts_retries_and_reports_last_error() {
		let attempts = AtomicUsize::new(0);
		let start = tokio::time::Instant::now();
		let result = retry_export(&settings(), || {
			attempts.fetch_add(1, Ordering::SeqCst);
			async { Err(AttemptFailure::Retryable("boom".into())) }
		})
		.await;
		assert_eq!(result.unwrap_err(), "boom");
		assert_eq!(attempts.load(Ordering::SeqCst), 4); // initial + 3 retries
		// 100 + 200 + 400ms.
		assert_eq!(start.elapsed(), Duration::from_millis(700));
	}

	#[tokio::test(start_paused = true)]
	async fn non_retryable_stops_immediately() {
		let attempts = AtomicUsize::new(0);
		let start = tokio::time::Instant::now();
		let result = retry_export(&settings(), || {
			attempts.fetch_add(1, Ordering::SeqCst);
			async { Err(AttemptFailure::NonRetryable("denied".into())) }
		})
		.await;
		assert_eq!(result.unwrap_err(), "denied");
		assert_eq!(attempts.load(Ordering::SeqCst), 1);
		assert_eq!(start.elapsed(), Duration::ZERO);
	}

	#[tokio::test(start_paused = true)]
	async fn throttle_seeds_backoff() {
		let attempts = AtomicUsize::new(0);
		let start = tokio::time::Instant::now();
		let result = retry_export(&settings(), || {
			let n = attempts.fetch_add(1, Ordering::SeqCst);
			async move {
				match n {
					0 => Err(AttemptFailure::Throttled(
						Duration::from_secs(2),
						"throttled".into(),
					)),
					1 => Err(AttemptFailure::Retryable("unavailable".into())),
					_ => Ok(()),
				}
			}
		})
		.await;
		assert!(result.is_ok());
		// First wait seeds from 2s server delay (cap raised to 2s); next backoff stays at the 2s cap.
		assert_eq!(start.elapsed(), Duration::from_secs(4));
	}

	#[tokio::test(start_paused = true)]
	async fn throttle_capped_at_30s() {
		let start = tokio::time::Instant::now();
		let attempts = AtomicUsize::new(0);
		let result = retry_export(&settings(), || {
			let n = attempts.fetch_add(1, Ordering::SeqCst);
			async move {
				if n == 0 {
					Err(AttemptFailure::Throttled(
						Duration::from_secs(600),
						"throttled".into(),
					))
				} else {
					Ok(())
				}
			}
		})
		.await;
		assert!(result.is_ok());
		assert_eq!(start.elapsed(), Duration::from_secs(30));
	}

	#[tokio::test(start_paused = true)]
	async fn backoff_capped_at_max_delay() {
		let s = ExportRetrySettings {
			max_delay: Duration::from_millis(150),
			..settings()
		};
		let start = tokio::time::Instant::now();
		let result = retry_export(&s, || async { Err(AttemptFailure::Retryable("x".into())) }).await;
		assert!(result.is_err());
		// 100 + 150 + 150ms.
		assert_eq!(start.elapsed(), Duration::from_millis(400));
	}

	#[tokio::test(start_paused = true)]
	async fn zero_retries_single_attempt() {
		let s = ExportRetrySettings {
			max_retries: 0,
			..settings()
		};
		let attempts = AtomicUsize::new(0);
		let result = retry_export(&s, || {
			attempts.fetch_add(1, Ordering::SeqCst);
			async { Err(AttemptFailure::Retryable("x".into())) }
		})
		.await;
		assert!(result.is_err());
		assert_eq!(attempts.load(Ordering::SeqCst), 1);
	}

	#[tokio::test(start_paused = true)]
	async fn per_attempt_timeout_counts_as_retryable() {
		let s = ExportRetrySettings {
			max_retries: 1,
			..settings()
		};
		let attempts = AtomicUsize::new(0);
		let start = tokio::time::Instant::now();
		let result = retry_export(&s, || {
			attempts.fetch_add(1, Ordering::SeqCst);
			async {
				tokio::time::timeout(Duration::from_millis(50), std::future::pending::<()>())
					.await
					.map_err(|_| AttemptFailure::Retryable("export deadline exceeded".into()))
			}
		})
		.await;
		assert_eq!(result.unwrap_err(), "export deadline exceeded");
		assert_eq!(attempts.load(Ordering::SeqCst), 2);
		// 2 x 50ms attempts + 100ms backoff.
		assert_eq!(start.elapsed(), Duration::from_millis(200));
	}
}
