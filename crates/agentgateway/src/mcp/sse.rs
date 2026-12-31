use std::sync::Arc;

use ::http::StatusCode;
use axum::extract::Query;
use axum::response::Sse;
use axum::response::sse::{Event, KeepAlive};
use axum_core::response::IntoResponse;
use futures_util::StreamExt;
use rmcp::model::{ClientJsonRpcMessage, ClientRequest};
use tokio_stream::wrappers::ReceiverStream;

use crate::http::{Request, Response, filters};
use crate::mcp::handler::RelayInputs;
use crate::mcp::session;
use crate::mcp::session::SessionManager;
use crate::proxy::ProxyError;
use crate::proxy::activation::{ActivationStart, ContinuedSession};
use crate::*;

pub struct LegacySSEService {
	session_manager: Arc<SessionManager>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostEventQuery {
	pub session_id: String,
}

impl LegacySSEService {
	pub fn new(session_manager: Arc<SessionManager>) -> Self {
		Self { session_manager }
	}

	pub async fn handle(
		&self,
		request: Request,
		inputs: RelayInputs,
	) -> Result<Response, ProxyError> {
		let method = request.method().clone();

		match method {
			http::Method::POST => self.handle_post(request, inputs).await,
			http::Method::GET => self.handle_get(request, inputs).await,
			_ => Err(ProxyError::MCP(mcp::Error::MethodNotAllowed)),
		}
	}

	pub async fn handle_post(
		&self,
		request: Request,
		inputs: RelayInputs,
	) -> Result<Response, ProxyError> {
		// Extract query parameters
		let Ok(Query(PostEventQuery { session_id })) =
			Query::<PostEventQuery>::try_from_uri(request.uri())
		else {
			return mcp::Error::InvalidSessionIdQuery.into();
		};
		let limit = http::buffer_limit(&request);
		let (mut part, body) = request.into_parts();
		let bytes = body.into_bytes(limit).await.map_err(|e| {
			if agent_http::is_length_limit_error(&e) {
				mcp::Error::PayloadTooLarge(limit)
			} else {
				mcp::Error::Deserialize(e)
			}
		})?;
		let message = serde_json::from_slice::<ClientJsonRpcMessage>(&bytes)
			.map_err(|err| mcp::Error::Deserialize(http::Error::new(err)))?;
		mcp::validate_client_message(&message)?;
		part.extensions.insert(ActivationStart::default());
		let mut ctx = crate::mcp::upstream::IncomingRequestContext::new(&part);
		*ctx.request.body_mut() = Some(bytes);

		let Some(mut session) = self
			.session_manager
			.get_session(&session_id, inputs, &ctx)?
		else {
			return mcp::Error::UnknownSession.into();
		};

		// To proxy SSE to streamable HTTP, we need to establish a GET stream for notifications.
		// We need to do this *after* the upstream session is established.
		// Here, we wait until the InitializeRequest is sent, and then establish the GET stream once it is.
		let is_init = matches!(&message, ClientJsonRpcMessage::Request(r) if matches!(&r.request, &ClientRequest::InitializeRequest(_)));
		let init_parts = if is_init { Some(part.clone()) } else { None };
		if !is_init {
			ctx.extensions_mut().insert(ContinuedSession);
		}
		let resp = session.send(ctx, message).await?;
		if is_init {
			trace!("received initialize request, establishing get stream");
			let get_stream = session.get_stream(init_parts.unwrap()).await?;
			if let Err(e) = session.forward_legacy_sse(get_stream).await {
				return mcp::Error::EstablishGetStream(e.to_string()).into();
			}
		}
		if let Err(e) = session.forward_legacy_sse(resp).await {
			return mcp::Error::ForwardLegacySse(e.to_string()).into();
		}
		Ok(accepted_response())
	}

	pub async fn handle_get(
		&self,
		request: Request,
		inputs: RelayInputs,
	) -> Result<Response, ProxyError> {
		let idle_ttl = inputs.backend.session_idle_ttl;
		let keep_alive = inputs.backend.sse_keep_alive;
		let backend_id = inputs.backend_id.clone();
		let (parts, _) = request.into_parts();
		let ctx = crate::mcp::upstream::IncomingRequestContext::new(&parts);
		let relay = inputs.build(&ctx, None)?;

		// GET requests establish an SSE stream.
		// We will return the sessionId, and all future responses will get sent on the rx channel to send to this channel.
		let (session, rx) = self
			.session_manager
			.create_legacy_session(backend_id, relay, idle_ttl, &ctx);
		let mut base_url = parts
			.extensions
			.get::<filters::OriginalUrl>()
			.map(|u| u.0.clone())
			.unwrap_or_else(|| parts.uri.clone());
		if let Err(e) = http::modify_url(&mut base_url, |url| {
			url.query_pairs_mut().append_pair("sessionId", &session.id);
			Ok(())
		}) {
			return mcp::Error::CreateSseUrl(e.to_string()).into();
		}
		let stream = futures::stream::once(futures::future::ok(
			Event::default().event("endpoint").data(
				base_url
					.path_and_query()
					.map(ToString::to_string)
					.unwrap_or_default(),
			),
		))
		.chain(
			ReceiverStream::new(rx).map(|message| match serde_json::to_string(&message) {
				Ok(bytes) => Ok(Event::default().event("message").data(&bytes)),
				Err(e) => Err(io::Error::new(io::ErrorKind::InvalidData, e)),
			}),
		);
		// An SSE stream that legitimately carries no traffic is indistinguishable from a dead
		// connection to anything in the path; without a keep-alive comment it gets reaped.
		let sse = match keep_alive {
			Some(interval) => Sse::new(stream)
				.keep_alive(KeepAlive::new().interval(interval))
				.into_response(),
			None => Sse::new(stream).into_response(),
		};
		Ok(sse.map(|body| {
			crate::http::Body::new(body).with_drop_guard(session::dropper(
				self.session_manager.clone(),
				session,
				parts,
			))
		}))
	}
}

fn accepted_response() -> Response {
	::http::Response::builder()
		.status(StatusCode::ACCEPTED)
		.body(crate::http::Body::empty())
		.expect("valid response")
}
