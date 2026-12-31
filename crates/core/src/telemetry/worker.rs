use std::fmt::Debug;
use std::io::{IoSlice, Write};
use std::thread;

use crossbeam_channel::{Receiver, RecvError, TryRecvError};

use super::log_metrics::{self, WriteErrors};
use super::msg::Msg;

pub(crate) struct Worker<T: Write + Send + 'static> {
	writer: T,
	receiver: Receiver<Msg>,
	shutdown: Receiver<()>,
	errors: WriteErrors,
	had_error: bool,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum WorkerState {
	Disconnected,
	Shutdown,
	Error,
}

impl<T: Write + Send + 'static> Worker<T> {
	pub(crate) fn new(
		receiver: Receiver<Msg>,
		writer: T,
		shutdown: Receiver<()>,
		errors: WriteErrors,
	) -> Worker<T> {
		Self {
			writer,
			receiver,
			shutdown,
			errors,
			had_error: false,
		}
	}

	#[inline]
	fn handle_recv(&mut self, result: Result<Msg, RecvError>) -> Result<Vec<u8>, WorkerState> {
		match result {
			Ok(Msg::Line(msg)) => Ok(msg),
			Ok(Msg::Shutdown) => Err(WorkerState::Shutdown),
			Err(_) => Err(WorkerState::Disconnected),
		}
	}

	fn handle_try_recv(
		&mut self,
		result: Result<Msg, TryRecvError>,
	) -> Result<Option<Vec<u8>>, WorkerState> {
		match result {
			Ok(Msg::Line(msg)) => Ok(Some(msg)),
			Err(TryRecvError::Empty) => Ok(None),
			Ok(Msg::Shutdown) => Err(WorkerState::Shutdown),
			Err(TryRecvError::Disconnected) => Err(WorkerState::Disconnected),
		}
	}

	/// Blocks on the first recv of each batch of logs, unless the
	/// channel is disconnected. Afterwards, grabs as many logs as
	/// it can off the channel, buffers them and attempts a flush.
	pub(crate) fn work(&mut self, mut buf: VectoredIOHelperInstance) -> Result<(), WorkerState> {
		// At high throughputs, we have more incoming messages than we can write out
		// So we batch up big batches of writes to collapse into a single syscall
		let msg = self.handle_recv(self.receiver.recv())?;
		buf.push(msg);
		let mut res = Ok(());
		while buf.can_push() {
			let try_recv_result = self.receiver.try_recv();
			match self.handle_try_recv(try_recv_result) {
				Ok(Some(msg)) => {
					buf.push(msg);
				},
				Ok(None) => break,
				Err(e) => res = Err(e),
			}
		}

		if let Err(e) = buf.flush(&mut self.writer) {
			log_metrics::record(&self.errors, &e);
			if !self.had_error {
				self.had_error = true;
				eprintln!("agentgateway log worker: write failed, dropping log batches: {e}");
			}
			return Err(WorkerState::Error);
		}
		res
	}

	/// Creates a worker thread that processes a channel until it's disconnected
	pub(crate) fn worker_thread(mut self, name: String) -> std::thread::JoinHandle<()> {
		thread::Builder::new()
			.name(name)
			.spawn(move || {
				let mut buf = VectoredIOHelper::new();
				loop {
					match self.work(buf.instance()) {
						Ok(()) => {},
						Err(WorkerState::Shutdown) | Err(WorkerState::Disconnected) => {
							let _ = self.shutdown.recv();
							break;
						},
						Err(WorkerState::Error) => {
							// Metric recorded in work(); keep draining the channel.
						},
					}
				}
				if let Err(e) = self.writer.flush() {
					eprintln!("Failed to flush. Error: {e}");
				}
			})
			.expect("failed to spawn `tracing-appender` non-blocking worker thread")
	}
}

// Nightly (https://github.com/rust-lang/rust/issues/70436)
fn write_all_vectored<T: Write>(
	file: &mut T,
	mut bufs: &mut [IoSlice<'_>],
) -> std::io::Result<usize> {
	// Guarantee that bufs is empty if it contains no data,
	// to avoid calling write_vectored if there is no data to be written.
	IoSlice::advance_slices(&mut bufs, 0);
	let mut total = 0;
	while !bufs.is_empty() {
		match file.write_vectored(bufs) {
			Ok(0) => {
				return Err(std::io::Error::new(
					std::io::ErrorKind::WriteZero,
					"failed to write whole buffer",
				));
			},
			Ok(n) => {
				total += n;
				IoSlice::advance_slices(&mut bufs, n)
			},
			Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => {},
			Err(e) => return Err(e),
		}
	}
	Ok(total)
}

const GROUP_SIZE: usize = 64;

pub(crate) struct VectoredIOHelper {
	bytes_buffer: Vec<Vec<u8>>,
}

impl VectoredIOHelper {
	pub fn new() -> Self {
		VectoredIOHelper {
			bytes_buffer: Vec::with_capacity(GROUP_SIZE),
		}
	}
	pub fn instance(&mut self) -> VectoredIOHelperInstance {
		self.bytes_buffer.clear();
		VectoredIOHelperInstance {
			bytes_buffer: &mut self.bytes_buffer,
		}
	}
}

pub(crate) struct VectoredIOHelperInstance<'a> {
	bytes_buffer: &'a mut Vec<Vec<u8>>,
}

impl<'a> VectoredIOHelperInstance<'a> {
	pub fn can_push(&mut self) -> bool {
		self.bytes_buffer.len() < self.bytes_buffer.capacity()
	}
	pub fn flush<T: Write>(&mut self, io: &mut T) -> std::io::Result<usize> {
		let mut iovs: [IoSlice; 64] = [IoSlice::new(&[]); GROUP_SIZE];
		for (i, b) in self.bytes_buffer.iter().enumerate() {
			iovs[i] = IoSlice::new(&b[..]);
		}
		let n = write_all_vectored(io, &mut iovs)?;
		io.flush()?;
		Ok(n)
	}
	pub fn push(&mut self, bytes: Vec<u8>) {
		self.bytes_buffer.push(bytes);
	}
}

#[cfg(test)]
mod tests {
	use crossbeam_channel::bounded;

	use super::*;
	use crate::telemetry::log_metrics::{self, Reason, WriteErrorLabels};
	use crate::telemetry::msg::Msg;

	struct FailingWriter {
		kind: std::io::ErrorKind,
	}
	impl Write for FailingWriter {
		fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
			Err(std::io::Error::from(self.kind))
		}
		fn write_vectored(&mut self, _: &[IoSlice<'_>]) -> std::io::Result<usize> {
			Err(std::io::Error::from(self.kind))
		}
		fn flush(&mut self) -> std::io::Result<()> {
			Ok(())
		}
	}

	#[test]
	fn counts_failed_batches_by_reason() {
		let (sender, receiver) = bounded(100);
		let (_shutdown_tx, shutdown_rx) = bounded(0);
		let errors = log_metrics::new();
		let mut worker = Worker::new(
			receiver,
			FailingWriter {
				kind: std::io::ErrorKind::BrokenPipe,
			},
			shutdown_rx,
			errors.clone(),
		);
		let mut buf = VectoredIOHelper::new();
		for _ in 0..3 {
			sender.send(Msg::Line(b"hello\n".to_vec())).unwrap();
			assert_eq!(worker.work(buf.instance()), Err(WorkerState::Error));
		}
		assert_eq!(
			errors
				.get_or_create(&WriteErrorLabels {
					reason: Reason::BrokenPipe
				})
				.get(),
			3
		);
		assert_eq!(
			errors
				.get_or_create(&WriteErrorLabels {
					reason: Reason::StorageFull
				})
				.get(),
			0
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
}
