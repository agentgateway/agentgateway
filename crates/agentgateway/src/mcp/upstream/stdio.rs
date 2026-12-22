use std::collections::HashMap;
use std::fmt;
use std::fmt::{Debug, Formatter};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use agent_core::prelude::*;
use futures_util::TryFutureExt;
use rmcp::model::{
	ClientJsonRpcMessage, ClientNotification, ClientRequest, JsonRpcMessage, JsonRpcRequest,
	RequestId, ServerJsonRpcMessage,
};
use rmcp::transport::{TokioChildProcess, Transport};
use tokio::sync::mpsc::Sender;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, error, warn};

use crate::mcp::mergestream::Messages;
use crate::mcp::upstream::{IncomingRequestContext, UpstreamError};

pub struct Process {
	sender: mpsc::Sender<QueuedMessage>,
	shutdown_tx: agent_core::responsechannel::Sender<(), Option<UpstreamError>>,
	event_stream: AtomicOption<mpsc::Sender<ServerJsonRpcMessage>>,
	pending_requests: Arc<Mutex<HashMap<RequestId, oneshot::Sender<ServerJsonRpcMessage>>>>,
	alive: Arc<AtomicBool>,
}

impl Process {
	pub fn is_alive(&self) -> bool {
		self.alive.load(Ordering::Acquire)
	}

	pub async fn stop(&self) -> Result<(), UpstreamError> {
		if !self.is_alive() {
			return Ok(());
		}
		let res = self
			.shutdown_tx
			.send_and_wait(())
			.await
			.map_err(|_| UpstreamError::Send)?;
		if let Some(err) = res {
			Err(err)
		} else {
			Ok(())
		}
	}
	pub async fn send_message(
		&self,
		req: JsonRpcRequest<ClientRequest>,
		ctx: &IncomingRequestContext,
	) -> Result<ServerJsonRpcMessage, UpstreamError> {
		if !self.is_alive() {
			return Err(UpstreamError::Recv);
		}
		let req_id = req.id.clone();
		let (sender, receiver) = oneshot::channel();

		self
			.pending_requests
			.lock()
			.unwrap()
			.insert(req_id.clone(), sender);
		// Remove the entry however this call ends, including when the caller drops it.
		let _pending = PendingRequest {
			pending: &self.pending_requests,
			id: req_id,
		};

		self.queue(JsonRpcMessage::Request(req), ctx).await?;
		receiver.await.map_err(|_| UpstreamError::Recv)
	}
	pub async fn get_event_stream(&self) -> Result<Messages, UpstreamError> {
		if !self.is_alive() {
			return Err(UpstreamError::Recv);
		}
		let (tx, rx) = tokio::sync::mpsc::channel(10);
		// This transport assumes a single active downstream event-stream consumer per
		// upstream session. Replacing the sender is acceptable for current MCP usage,
		// where one session owns one active GET/SSE stream, but it is not a general
		// multi-subscriber broadcast mechanism.
		self.event_stream.store(Some(Arc::new(tx)));
		Ok(Messages::from(rx))
	}
	pub async fn send_notification(
		&self,
		req: ClientNotification,
		ctx: &IncomingRequestContext,
	) -> Result<(), UpstreamError> {
		if !self.is_alive() {
			return Err(UpstreamError::Send);
		}
		self.queue(JsonRpcMessage::notification(req), ctx).await
	}

	pub async fn send_client_message(
		&self,
		msg: ClientJsonRpcMessage,
		ctx: &IncomingRequestContext,
	) -> Result<(), UpstreamError> {
		if !self.is_alive() {
			return Err(UpstreamError::Send);
		}
		self.queue(msg, ctx).await
	}

	/// Waits until the message is sent. Only a rejected client credential is returned; other send
	/// failures stop the transport, which fails pending requests.
	async fn queue(
		&self,
		msg: ClientJsonRpcMessage,
		ctx: &IncomingRequestContext,
	) -> Result<(), UpstreamError> {
		let (rejected_tx, rejected_rx) = oneshot::channel();
		self
			.sender
			.send((msg, ctx.clone(), rejected_tx))
			.await
			.map_err(|_| UpstreamError::Send)?;
		match rejected_rx.await {
			Ok(rejection) => Err(rejection),
			Err(_) => Ok(()),
		}
	}
}

struct PendingRequest<'a> {
	pending: &'a Mutex<HashMap<RequestId, oneshot::Sender<ServerJsonRpcMessage>>>,
	id: RequestId,
}

impl Drop for PendingRequest<'_> {
	fn drop(&mut self) {
		self.pending.lock().unwrap().remove(&self.id);
	}
}

type QueuedMessage = (
	ClientJsonRpcMessage,
	IncomingRequestContext,
	oneshot::Sender<UpstreamError>,
);

impl Process {
	pub fn new(mut proc: impl MCPTransport) -> Self {
		let (sender_tx, mut sender_rx) = mpsc::channel::<QueuedMessage>(10);
		let (shutdown_tx, mut shutdown_rx) =
			agent_core::responsechannel::new::<(), Option<UpstreamError>>(10);
		let pending_requests = Arc::new(Mutex::new(HashMap::<
			RequestId,
			oneshot::Sender<ServerJsonRpcMessage>,
		>::new()));
		let pending_requests_clone = pending_requests.clone();
		let event_stream: AtomicOption<Sender<ServerJsonRpcMessage>> = Default::default();
		let event_stream_send: AtomicOption<Sender<ServerJsonRpcMessage>> = event_stream.clone();
		let alive = Arc::new(AtomicBool::new(true));
		let alive_task = alive.clone();

		tokio::spawn(async move {
			let mut terminal_err = None;
			let mut shutdown_resp = None;
			loop {
				tokio::select! {
					req = sender_rx.recv() => match req {
						// The caller gave up (e.g. timed out) while this was queued.
						Some((_, _, rejected)) if rejected.is_closed() => {},
						Some((msg, ctx, rejected)) => match proc.send(msg, &ctx).await {
							Ok(()) => {},
							// Rejected before anything was sent, so the transport is still usable.
							Err(e)
								if e.is_client_bearer_token_rejection()
									|| matches!(
										e,
										UpstreamError::Http(crate::mcp::ClientError::Proxy(
											crate::proxy::ProxyError::AuthorizationFailed
										))
									) =>
							{
								let _ = rejected.send(e);
							},
							Err(e) => {
								error!("Error sending message to stdio process: {:?}", e);
								terminal_err = Some(e);
								break;
							},
						},
						None => break,
					},
					msg = proc.receive() => {
						match msg {
							Some(JsonRpcMessage::Response(res)) => {
								let req_id = res.id.clone();
								if let Some(sender) = pending_requests_clone.lock().unwrap().remove(&req_id) {
									let _ = sender.send(ServerJsonRpcMessage::Response(res));
								}
							},
							Some(JsonRpcMessage::Error(err)) => {
								// An error carrying a request id terminates that request, like a response.
								// An id-less error can't be matched, so it belongs on the event stream.
								match err.id.as_ref() {
									Some(id) => {
										if let Some(sender) = pending_requests_clone.lock().unwrap().remove(id) {
											let _ = sender.send(ServerJsonRpcMessage::Error(err));
										} else {
											debug!("dropping stdio error for unknown request id {id:?}");
										}
									},
									None => {
										if let Some(sender) = event_stream_send.load().as_ref() {
											let _ = sender.send(JsonRpcMessage::Error(err)).await;
										}
									},
								}
							},
							Some(other) => {
								if let Some(sender) = event_stream_send.load().as_ref() {
									let _ = sender.send(other).await;
								}
							},
							None => {
								terminal_err = Some(UpstreamError::StdioShutdown);
								break;
							}
						}
					},
					req = shutdown_rx.recv() => match req {
						Some((_, resp)) => {
							shutdown_resp = Some(resp);
							break;
						},
						None => break,
					},
				}
			}

			alive_task.store(false, Ordering::Release);
			event_stream_send.store(None);
			pending_requests_clone.lock().unwrap().clear();

			let close_err = proc.close().await.err();
			if let Some(e) = close_err.as_ref() {
				warn!("Error shutting down stdio process: {:?}", e);
			}
			if let Some(resp) = shutdown_resp {
				let _ = resp.send(terminal_err.or(close_err));
			}
		});

		Self {
			sender: sender_tx,
			shutdown_tx,
			event_stream,
			pending_requests,
			alive,
		}
	}
}

impl Debug for Process {
	fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
		f.debug_struct("Process").finish()
	}
}

pub trait MCPTransport: Send + 'static {
	/// Send a message to the transport
	///
	/// Notice that the future returned by this function should be `Send` and `'static`.
	/// It's because the sending message could be executed concurrently.
	fn send(
		&mut self,
		item: ClientJsonRpcMessage,
		user_headers: &IncomingRequestContext,
	) -> impl Future<Output = Result<(), UpstreamError>> + Send + 'static;

	/// Receive a message from the transport, this operation is sequential.
	fn receive(&mut self) -> impl Future<Output = Option<ServerJsonRpcMessage>> + Send;

	/// Close the transport
	fn close(&mut self) -> impl Future<Output = Result<(), UpstreamError>> + Send;
}

impl MCPTransport for TokioChildProcess {
	fn send(
		&mut self,
		item: ClientJsonRpcMessage,
		_: &IncomingRequestContext,
	) -> impl Future<Output = Result<(), UpstreamError>> + Send + 'static {
		Transport::send(self, item).map_err(Into::into)
	}

	fn receive(&mut self) -> impl Future<Output = Option<ServerJsonRpcMessage>> + Send {
		Transport::receive(self)
	}

	fn close(&mut self) -> impl Future<Output = Result<(), UpstreamError>> + Send {
		Transport::close(self).map_err(Into::into)
	}
}

#[cfg(test)]
mod tests {
	use futures_util::StreamExt;
	use rmcp::model::{ClientRequest, JsonRpcRequest, RequestId};
	use tokio::time::{Duration, timeout};

	use super::*;
	use crate::http::filters::BackendRequestTimeout;
	use crate::mcp::upstream::Upstream;
	use crate::proxy::ProxyError;

	struct FailOnSendTransport;

	impl MCPTransport for FailOnSendTransport {
		fn send(
			&mut self,
			_: ClientJsonRpcMessage,
			_: &IncomingRequestContext,
		) -> impl Future<Output = Result<(), UpstreamError>> + Send + 'static {
			std::future::ready(Err(UpstreamError::InvalidRequest("boom".to_string())))
		}

		fn receive(&mut self) -> impl Future<Output = Option<ServerJsonRpcMessage>> + Send {
			std::future::pending()
		}

		fn close(&mut self) -> impl Future<Output = Result<(), UpstreamError>> + Send {
			std::future::ready(Ok(()))
		}
	}

	struct SilentTransport;

	impl MCPTransport for SilentTransport {
		fn send(
			&mut self,
			_: ClientJsonRpcMessage,
			_: &IncomingRequestContext,
		) -> impl Future<Output = Result<(), UpstreamError>> + Send + 'static {
			std::future::ready(Ok(()))
		}

		fn receive(&mut self) -> impl Future<Output = Option<ServerJsonRpcMessage>> + Send {
			std::future::pending()
		}

		fn close(&mut self) -> impl Future<Output = Result<(), UpstreamError>> + Send {
			std::future::ready(Ok(()))
		}
	}

	struct ErrorReplyTransport {
		tx: mpsc::Sender<ServerJsonRpcMessage>,
		rx: mpsc::Receiver<ServerJsonRpcMessage>,
	}

	impl MCPTransport for ErrorReplyTransport {
		fn send(
			&mut self,
			item: ClientJsonRpcMessage,
			_: &IncomingRequestContext,
		) -> impl Future<Output = Result<(), UpstreamError>> + Send + 'static {
			let tx = self.tx.clone();
			async move {
				if let JsonRpcMessage::Request(req) = item {
					let err = rmcp::model::JsonRpcError::new(
						Some(req.id),
						rmcp::ErrorData::invalid_request(
							"connection is locked to the legacy handshake era",
							None,
						),
					);
					let _ = tx.send(ServerJsonRpcMessage::Error(err)).await;
				}
				Ok(())
			}
		}

		fn receive(&mut self) -> impl Future<Output = Option<ServerJsonRpcMessage>> + Send {
			self.rx.recv()
		}

		fn close(&mut self) -> impl Future<Output = Result<(), UpstreamError>> + Send {
			std::future::ready(Ok(()))
		}
	}

	#[tokio::test]
	async fn test_process_error_reply_resolves_pending_request() {
		let (tx, rx) = mpsc::channel(4);
		let proc = Process::new(ErrorReplyTransport { tx, rx });
		let req = JsonRpcRequest {
			jsonrpc: Default::default(),
			id: RequestId::Number(1),
			request: ClientRequest::PingRequest(Default::default()),
		};

		let resp = timeout(
			Duration::from_secs(1),
			proc.send_message(req, &IncomingRequestContext::empty()),
		)
		.await
		.expect("an error reply must resolve the pending request, not hang")
		.unwrap();

		match resp {
			ServerJsonRpcMessage::Error(e) => assert_eq!(e.id, Some(RequestId::Number(1))),
			other => panic!("expected error reply, got {other:?}"),
		}
	}

	#[tokio::test(start_paused = true)]
	async fn test_stdio_times_out_unanswered_request() {
		let upstream = Upstream::McpStdio(Process::new(SilentTransport));
		let req = JsonRpcRequest {
			jsonrpc: Default::default(),
			id: RequestId::Number(1),
			request: ClientRequest::PingRequest(Default::default()),
		};
		let mut ctx = IncomingRequestContext::empty();
		ctx.request.ctx.backend_timeout = Some(BackendRequestTimeout(Duration::from_secs(2)));

		let Err(err) = upstream.generic_stream("stalled", req, &ctx).await else {
			panic!("expected timeout");
		};

		assert!(matches!(
			err,
			UpstreamError::Proxy(ProxyError::UpstreamCallTimeout)
		));
		let Upstream::McpStdio(proc) = upstream else {
			unreachable!()
		};
		assert!(proc.pending_requests.lock().unwrap().is_empty());
		assert!(proc.is_alive());
	}

	#[tokio::test]
	async fn test_process_fails_pending_requests_when_transport_dies() {
		let proc = Process::new(FailOnSendTransport);
		let req = JsonRpcRequest {
			jsonrpc: Default::default(),
			id: RequestId::Number(1),
			request: ClientRequest::PingRequest(Default::default()),
		};

		let err = proc
			.send_message(req, &IncomingRequestContext::empty())
			.await
			.unwrap_err();

		assert!(matches!(err, UpstreamError::Recv));
		assert!(!proc.is_alive());
	}

	#[tokio::test]
	async fn test_process_closes_event_stream_when_transport_dies() {
		let proc = Process::new(FailOnSendTransport);
		let mut events = proc.get_event_stream().await.unwrap();
		let req = JsonRpcRequest {
			jsonrpc: Default::default(),
			id: RequestId::Number(1),
			request: ClientRequest::PingRequest(Default::default()),
		};

		let _ = proc
			.send_message(req, &IncomingRequestContext::empty())
			.await;

		let next = timeout(Duration::from_secs(1), events.next())
			.await
			.unwrap();
		assert!(next.is_none());
	}

	#[tokio::test]
	async fn test_process_rejects_new_event_stream_when_dead() {
		let proc = Process::new(FailOnSendTransport);
		let req = JsonRpcRequest {
			jsonrpc: Default::default(),
			id: RequestId::Number(1),
			request: ClientRequest::PingRequest(Default::default()),
		};

		let _ = proc
			.send_message(req, &IncomingRequestContext::empty())
			.await;

		let err = match proc.get_event_stream().await {
			Ok(_) => panic!("expected dead process to reject new event stream"),
			Err(err) => err,
		};
		assert!(matches!(err, UpstreamError::Recv));
	}
}
