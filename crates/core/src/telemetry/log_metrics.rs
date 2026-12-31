// Metrics for log worker IO write failures (issue #4778).
use std::io;

use once_cell::sync::OnceCell;
use prometheus_client::encoding::{EncodeLabelSet, EncodeLabelValue};
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::registry::Registry;

/// Bounded reason a log write batch failed.
#[derive(Clone, Copy, Hash, Debug, PartialEq, Eq, EncodeLabelValue)]
pub enum Reason {
	BrokenPipe,
	StorageFull,
	WriteZero,
	Other,
}

impl Reason {
	fn from_kind(kind: io::ErrorKind) -> Self {
		match kind {
			io::ErrorKind::BrokenPipe => Self::BrokenPipe,
			io::ErrorKind::StorageFull => Self::StorageFull,
			io::ErrorKind::WriteZero => Self::WriteZero,
			_ => Self::Other,
		}
	}

	const ALL: [Reason; 4] = [
		Self::BrokenPipe,
		Self::StorageFull,
		Self::WriteZero,
		Self::Other,
	];
}

#[derive(Clone, Hash, Debug, PartialEq, Eq, EncodeLabelSet)]
pub struct WriteErrorLabels {
	pub reason: Reason,
}

/// Failed log write batches, by reason.
pub type WriteErrors = Family<WriteErrorLabels, Counter>;

/// Creates the family with all reason children present at zero.
pub fn new() -> WriteErrors {
	let errors = WriteErrors::default();
	for reason in Reason::ALL {
		let _ = errors.get_or_create(&WriteErrorLabels { reason });
	}
	errors
}

/// Records one failed write batch, classified by IO error kind.
pub fn record(errors: &WriteErrors, err: &io::Error) {
	errors
		.get_or_create(&WriteErrorLabels {
			reason: Reason::from_kind(err.kind()),
		})
		.inc();
}

static WRITE_ERRORS: OnceCell<WriteErrors> = OnceCell::new();

/// Stores the shared family so it can be registered with the metrics registry later.
pub(crate) fn init_global(errors: &WriteErrors) {
	let _ = WRITE_ERRORS.set(errors.clone());
}

/// Registers the log write error counter, if logging was initialized.
pub fn register(registry: &mut Registry) {
	if let Some(errors) = WRITE_ERRORS.get() {
		register_errors(registry, errors.clone());
	}
}

fn register_errors(registry: &mut Registry, errors: WriteErrors) {
	registry.register(
		"log_write_errors",
		"Total number of log write batches that failed due to an IO error and were dropped",
		errors,
	);
}

#[cfg(test)]
mod tests {
	use prometheus_client::encoding::text::encode;

	use super::*;

	#[test]
	fn classifies_error_kinds() {
		assert_eq!(
			Reason::from_kind(io::ErrorKind::BrokenPipe),
			Reason::BrokenPipe
		);
		assert_eq!(
			Reason::from_kind(io::ErrorKind::StorageFull),
			Reason::StorageFull
		);
		assert_eq!(
			Reason::from_kind(io::ErrorKind::WriteZero),
			Reason::WriteZero
		);
		assert_eq!(Reason::from_kind(io::ErrorKind::Other), Reason::Other);
		assert_eq!(
			Reason::from_kind(io::ErrorKind::PermissionDenied),
			Reason::Other
		);
	}

	#[test]
	fn record_increments_matching_reason() {
		let errors = new();
		record(&errors, &io::Error::from(io::ErrorKind::BrokenPipe));
		record(&errors, &io::Error::from(io::ErrorKind::BrokenPipe));
		record(&errors, &io::Error::from(io::ErrorKind::StorageFull));
		assert_eq!(
			errors
				.get_or_create(&WriteErrorLabels {
					reason: Reason::BrokenPipe
				})
				.get(),
			2
		);
		assert_eq!(
			errors
				.get_or_create(&WriteErrorLabels {
					reason: Reason::StorageFull
				})
				.get(),
			1
		);
		assert_eq!(
			errors
				.get_or_create(&WriteErrorLabels {
					reason: Reason::WriteZero
				})
				.get(),
			0
		);
		assert_eq!(
			errors
				.get_or_create(&WriteErrorLabels {
					reason: Reason::Other
				})
				.get(),
			0
		);
	}

	#[test]
	fn encodes_all_reasons_with_total_suffix() {
		let errors = new();
		record(&errors, &io::Error::from(io::ErrorKind::BrokenPipe));
		let mut registry = Registry::default();
		let sub = registry.sub_registry_with_prefix("agentgateway");
		register_errors(sub, errors);
		let mut buf = String::new();
		encode(&mut buf, &registry).unwrap();
		assert!(
			buf.contains("agentgateway_log_write_errors_total{reason=\"BrokenPipe\"} 1"),
			"{buf}"
		);
		assert!(
			buf.contains("agentgateway_log_write_errors_total{reason=\"StorageFull\"} 0"),
			"{buf}"
		);
		assert!(
			buf.contains("agentgateway_log_write_errors_total{reason=\"WriteZero\"} 0"),
			"{buf}"
		);
		assert!(
			buf.contains("agentgateway_log_write_errors_total{reason=\"Other\"} 0"),
			"{buf}"
		);
	}
}
