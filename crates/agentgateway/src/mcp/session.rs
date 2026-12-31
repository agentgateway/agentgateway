use std::borrow::Cow;
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use ::http::StatusCode;
use ::http::header::CONTENT_TYPE;
use ::http::request::Parts;
use agent_core::prelude::AssertSize;
use agent_core::strng::Strng;
use agent_core::version::BuildInfo;
use anyhow::anyhow;
use futures_util::StreamExt;
use headers::HeaderMapExt;
use http_body_util::BodyExt as _;
use rmcp::model::{
	ClientConfig, ClientJsonRpcMessage, ClientNotification, ClientRequest, ConstString, GetMeta,
	Implementation, InitializeRequest, JsonRpcRequest, ProtocolVersion, Reference, RequestId,
	RequestMetaObject, ServerJsonRpcMessage,
};
use rmcp::transport::common::http_header::{EVENT_STREAM_MIME_TYPE, JSON_MIME_TYPE};
use sse_stream::{KeepAlive, Sse, SseBody, SseStream};
use tokio::sync::mpsc::{Receiver, Sender};

use crate::http::Response;
use crate::mcp::handler::{Relay, RelayInputs, ResolveKind};
use crate::mcp::mergestream::Messages;
use crate::mcp::streamablehttp::{ServerSseMessage, StreamableHttpPostResponse};
use crate::mcp::subscriptions::ResourceSubscription;
use crate::mcp::upstream::{IncomingRequestContext, UpstreamError};
use crate::mcp::{ClientError, events, rbac};
use crate::proxy::ProxyError;
use crate::proxy::httpproxy::PolicyClient;
use crate::telemetry::log::AsyncLog;
use crate::types::agent::ResourceName;
use crate::{mcp, *};

// send_internal is awaited inline, so its size can enlarge every send future that awaits it.
// A larger future usually means some value is now held across an await.
const SEND_INTERNAL_FUTURE_SIZE: usize = 6 * 1024;

#[derive(Debug, Clone)]
pub struct Session {
	encoder: http::sessionpersistence::Encoder,
	relay: Arc<Relay>,
	pub id: Arc<str>,
	tx: Option<Sender<ServerJsonRpcMessage>>,
	// Stateless requests still use Session internally, but this ID is not an MCP protocol session
	// ID: it is neither registered nor sent to the client and must not appear in access logs.
	synthetic: bool,
	// The user that opened the session, see caller_identity.
	owner: Option<serde_json::Value>,
}

#[derive(Debug, Clone)]
struct SessionEntry {
	session: Session,
	backend_id: ResourceName,
	last_access: Instant,
	idle_ttl: Duration,
}

const SESSION_REAP_INTERVAL: Duration = Duration::from_secs(30);

impl Session {
	/// send a message to upstream server(s)
	pub async fn send(
		&mut self,
		ctx: IncomingRequestContext,
		message: ClientJsonRpcMessage,
	) -> Result<Response, ProxyError> {
		let req_id = match &message {
			ClientJsonRpcMessage::Request(r) => Some(r.id.clone()),
			_ => None,
		};
		let res = self
			.send_internal(ctx, message)
			.assert_size::<{ SEND_INTERNAL_FUTURE_SIZE }>()
			.await;
		Self::handle_error(req_id, res, false).await
	}

	/// Send a downstream message to upstream server(s) in gateway stateless mode.
	/// When `initialize_upstream` is true, every non-initialize message gets a
	/// gateway-generated InitializeRequest first because many legacy servers
	/// require initialize before any other request. The caller sets it to false
	/// for modern requests, which are forwarded as-is without a synthetic
	/// handshake.
	pub async fn stateless_send_and_initialize(
		&mut self,
		ctx: IncomingRequestContext,
		message: ClientJsonRpcMessage,
		initialize_upstream: bool,
	) -> Result<Response, ProxyError> {
		let req_id = match &message {
			ClientJsonRpcMessage::Request(r) => Some(r.id.clone()),
			_ => None,
		};
		let is_init = matches!(&message,
			ClientJsonRpcMessage::Request(r) if matches!(r.request, ClientRequest::InitializeRequest(_)));
		if initialize_upstream && !is_init {
			let mut client_info = get_client_info();
			if let Some(protocol_version) = crate::mcp::streamablehttp::protocol_version_header(
				ctx.request.headers(),
				req_id.clone(),
				true,
			)? {
				client_info.protocol_version = protocol_version;
			}
			let request = match &message {
				ClientJsonRpcMessage::Request(r) => Some(&r.request),
				_ => None,
			};
			if matches!(
				request,
				Some(
					ClientRequest::ListSkillsRequest(_)
						| ClientRequest::GetSkillRequest(_)
						| ClientRequest::ReadResourceDirectoryRequest(_)
				)
			) {
				client_info
					.capabilities
					.extensions
					.get_or_insert_default()
					.insert(
						rmcp::model::SKILLS_EXTENSION_ID.to_string(),
						Default::default(),
					);
			}
			let init_request = rmcp::model::InitializeRequest::new(client_info);
			// Initialize only the owner of a directly addressed request. Unprefixed
			// tool and prompt lookups still need every target initialized.
			let name = match request {
				Some(ClientRequest::CallToolRequest(r)) => Some(&*r.params.name),
				Some(ClientRequest::GetPromptRequest(r)) => Some(r.params.name.as_str()),
				_ => None,
			};
			let uri = match request {
				Some(ClientRequest::ReadResourceRequest(r)) => Some(&r.params.uri),
				Some(ClientRequest::GetSkillRequest(r)) => Some(&r.params.uri),
				Some(ClientRequest::ReadResourceDirectoryRequest(r)) => Some(&r.params.uri),
				_ => None,
			};
			let target = if let Some(uri) = uri {
				Some(self.relay.parse_resource_uri(uri).map(|(target, _)| target))
			} else {
				name.filter(|_| !self.relay.needs_resolution()).map(|name| {
					self
						.relay
						.parse_resource_name(name)
						.map(|(target, _)| target)
				})
			};
			match target {
				Some(Ok(service_name)) => {
					let res = self
						.send_init_single(ctx.clone(), init_request, service_name)
						.await;
					if let Some(id) = self.encode_id() {
						self.id = id;
					}
					Self::handle_error(Some(RequestId::Number(0)), res, false).await?;
					// Now send the initialized notification
					let _ = Self::handle_error(
						None,
						self
							.send_initialized_notification_single(ctx.clone(), service_name)
							.await,
						false,
					)
					.await?;
				},
				Some(Err(err)) => return Self::handle_error(req_id, Err(err), false).await,
				None => {
					// We should fan out the initialize request to all MCP servers
					let _ = self
						.send(
							ctx.clone(),
							ClientJsonRpcMessage::request(init_request.into(), RequestId::Number(0)),
						)
						.await?;
					let notification = ClientJsonRpcMessage::notification(
						rmcp::model::InitializedNotification {
							method: Default::default(),
							extensions: Default::default(),
						}
						.into(),
					);
					let _ = self.send(ctx.clone(), notification).await?;
				},
			}
		}
		// Now we can send the message like normal (if it's tools/call, it'll go to the initialized target)
		if initialize_upstream {
			return self.send(ctx, message).await;
		}
		let res = self
			.send_internal(ctx, message)
			.assert_size::<{ SEND_INTERNAL_FUTURE_SIZE }>()
			.await;
		match res {
			// Modern requests are never part of a legacy session, so method-not-found can use its
			// 404 status; on the legacy `send` path a 404 would signal session termination.
			Err(UpstreamError::InvalidMethod(method)) if req_id.is_some() => {
				Err(mcp::Error::MethodNotFound(req_id, method).into())
			},
			other => Self::handle_error(req_id, other, true).await,
		}
	}

	/// Encodes the current upstream sessions into a session ID.
	fn encode_id(&self) -> Option<Arc<str>> {
		let sessions = self.relay.get_sessions()?;
		let (backend, owner) = match self.encoder {
			http::sessionpersistence::Encoder::Aes(_) => (
				self.relay.backend_id.as_ref().map(ToString::to_string),
				self.owner.clone(),
			),
			http::sessionpersistence::Encoder::Base64(_) => (None, None),
		};
		let state = http::sessionpersistence::SessionState::MCP(
			http::sessionpersistence::MCPSessionState::new(sessions, backend, owner),
		);
		state.encode(&self.encoder).ok().map(Into::into)
	}

	pub fn with_inputs(
		mut self,
		inputs: RelayInputs,
		ctx: &IncomingRequestContext,
	) -> Result<Self, mcp::Error> {
		self.relay = Arc::new(inputs.build(ctx, Some(&self.relay))?);
		Ok(self)
	}

	async fn authorize_prompt_request<'a, 'b: 'a>(
		&'a self,
		name: &'b str,
		method: &Strng,
		log: &AsyncLog<mcp::MCPInfo>,
		cel: &rbac::CelExecWrapper,
		ctx: &IncomingRequestContext,
		meta: Option<&RequestMetaObject>,
	) -> Result<(Cow<'a, str>, &'b str), UpstreamError> {
		let (service_name, prompt) = self
			.relay
			.resolve_resource_name(ResolveKind::Prompt, name, ctx, meta)
			.await?;
		log.non_atomic_mutate(|l| {
			l.set_prompt(service_name.to_string(), prompt.to_string());
		});
		if !self.relay.policies.validate(
			&rbac::ResourceType::Prompt(rbac::ResourceId::new(
				service_name.to_string(),
				prompt.to_string(),
			)),
			method,
			cel,
		) {
			return Err(UpstreamError::Authorization {
				resource_type: "prompt".to_string(),
				resource_name: name.to_string(),
			});
		}
		Ok((service_name, prompt))
	}

	fn authorize_resource_request(
		&self,
		service_name: &str,
		uri: &str,
		method: &Strng,
		log: &AsyncLog<mcp::MCPInfo>,
		cel: &rbac::CelExecWrapper,
	) -> Result<(), UpstreamError> {
		log.non_atomic_mutate(|l| {
			l.set_resource(service_name.to_string(), uri.to_string());
		});
		if !self.relay.policies.validate(
			&rbac::ResourceType::Resource(rbac::ResourceId::new(
				service_name.to_string(),
				uri.to_string(),
			)),
			method,
			cel,
		) {
			return Err(UpstreamError::Authorization {
				resource_type: "resource".to_string(),
				resource_name: uri.to_string(),
			});
		}
		Ok(())
	}

	// task_id here is the resolved upstream id, not the client-visible `target+id` form.
	#[allow(clippy::too_many_arguments)]
	async fn authorize_task_request<P>(
		&self,
		service_name: &str,
		task_id: &str,
		method: &Strng,
		params: &mut P,
		extensions: &mut rmcp::model::Extensions,
		ctx: &mut IncomingRequestContext,
		log: &AsyncLog<mcp::MCPInfo>,
	) -> Result<(), UpstreamError>
	where
		P: mcp::guardrails::GuardrailParams,
	{
		log.non_atomic_mutate(|l| {
			l.set_task(service_name.to_string(), task_id.to_string());
		});
		self
			.authorize_with_ctx(
				service_name,
				method,
				params,
				extensions,
				ctx,
				rbac::ResourceType::Task(rbac::ResourceId::new(
					service_name.to_string(),
					task_id.to_string(),
				)),
				"task",
				task_id,
			)
			.await
	}

	#[allow(clippy::too_many_arguments)]
	async fn authorize_with_ctx<P>(
		&self,
		backend: &str,
		method: &Strng,
		params: &mut P,
		extensions: &mut rmcp::model::Extensions,
		ctx: &mut IncomingRequestContext,
		res: rbac::ResourceType,
		resource_type: &str,
		resource_name: &str,
	) -> Result<(), UpstreamError>
	where
		P: mcp::guardrails::GuardrailParams,
	{
		// run guardrails before other policies, as it may add context to CEL
		self
			.relay
			.maybe_run_guardrails_call_request(backend, method, params, extensions, ctx)
			.await?;
		let cel = rbac::CelExecWrapper::from(ctx.clone());
		if self.relay.policies.validate(&res, method, &cel) {
			Ok(())
		} else {
			Err(UpstreamError::Authorization {
				resource_type: resource_type.to_string(),
				resource_name: resource_name.to_string(),
			})
		}
	}

	/// True when some upstream's `delete` does teardown work even without an upstream
	/// session id (stdio processes, SSE streams).
	pub fn has_connection_teardown(&self) -> bool {
		self.relay.upstreams.has_connection_teardown()
	}

	/// delete any active sessions
	pub async fn delete_session(&self, parts: Parts) -> Result<Response, ProxyError> {
		let ctx = IncomingRequestContext::new(&parts);
		let (log, _cel) = mcp::handler::setup_request_log(&ctx);
		let session_id = (!self.synthetic).then(|| self.id.to_string());
		log.non_atomic_mutate(|l| {
			// NOTE: l.method_name keep None to respect the metrics logic: not handle GET, DELETE.
			l.session_id = session_id;
		});
		Self::handle_error(None, self.relay.send_fanout_deletion(ctx).await, false).await
	}

	/// forward_legacy_sse takes an upstream Response and forwards all messages to the SSE data stream.
	/// In SSE, POST requests always just get a 202 response and the messages go on a separate stream.
	/// Note: its plausible we could rewrite the rest of the proxy to return a more structured type than
	/// `Response` here, so we don't have to re-process it. However, since SSE is deprecated its best to
	/// optimize for the non-deprecated code paths; this works fine.
	pub async fn forward_legacy_sse(&self, resp: Response) -> Result<(), ClientError> {
		let Some(tx) = self.tx.clone() else {
			return Err(ClientError::new(anyhow!(
				"may only be called for SSE streams",
			)));
		};
		let content_type = resp.headers().get(CONTENT_TYPE);
		let sse = match content_type {
			Some(ct) if ct.as_bytes().starts_with(EVENT_STREAM_MIME_TYPE.as_bytes()) => {
				trace!("forward SSE got SSE stream response");
				let content_encoding = resp.headers().typed_get::<headers::ContentEncoding>();
				let (body, _encoding) =
					crate::http::compression::decompress_body(resp.into_body(), content_encoding.as_ref())
						.map_err(ClientError::new)?;
				let event_stream = SseStream::from_bytes_stream(body.into_data_stream()).boxed();
				StreamableHttpPostResponse::Sse(event_stream, None)
			},
			Some(ct) if ct.as_bytes().starts_with(JSON_MIME_TYPE.as_bytes()) => {
				trace!("forward SSE got single JSON response");
				let message = json::from_response_body::<ServerJsonRpcMessage>(resp)
					.await
					.map_err(ClientError::new)?;
				StreamableHttpPostResponse::Json(message, None)
			},
			_ => {
				trace!("forward SSE got accepted, no action needed");
				return Ok(());
			},
		};
		let mut ms: Messages = sse.try_into()?;
		tokio::spawn(async move {
			while let Some(Ok(msg)) = ms.next().await {
				let Ok(()) = tx.send(msg).await else {
					return;
				};
			}
		});
		Ok(())
	}

	/// get_stream establishes a stream for server-sent messages
	pub async fn get_stream(&self, parts: Parts) -> Result<Response, ProxyError> {
		let ctx = IncomingRequestContext::new(&parts);
		let (log, _cel) = mcp::handler::setup_request_log(&ctx);
		let session_id = (!self.synthetic).then(|| self.id.to_string());
		log.non_atomic_mutate(|l| {
			// NOTE: l.method_name keep None to respect the metrics logic: which do not want to handle GET, DELETE.
			l.session_id = session_id;
		});
		Self::handle_error(None, self.relay.send_fanout_get(ctx).await, false).await
	}

	async fn handle_error(
		req_id: Option<RequestId>,
		d: Result<Response, UpstreamError>,
		downstream_modern: bool,
	) -> Result<Response, ProxyError> {
		match d {
			Ok(r) => Ok(r),
			Err(UpstreamError::Http(ClientError::Status(resp))) => {
				Err(mcp::Error::UpstreamError(Box::new(http::SyncResponse::new(*resp))).into())
			},
			Err(UpstreamError::Proxy(p)) => Err(p),
			// Preserve backend-auth, authorization and unknown-session classification, and responses from backend
			// policies (such as an ext_authz deny), through the MCP HTTP transport.
			Err(UpstreamError::Http(ClientError::Proxy(
				p @ (ProxyError::InvalidRequest
				| ProxyError::AuthorizationFailed
				| ProxyError::BackendAuthenticationFailed(_)
				| ProxyError::JwtAuthenticationFailure(_)
				| ProxyError::McpAuthenticationFailure(_, _)
				| ProxyError::DirectResponse { .. }
				| ProxyError::MCP(mcp::Error::UnknownSession)),
			))) => Err(p),
			Err(UpstreamError::Authorization {
				resource_type,
				resource_name,
			}) if req_id.is_some() => {
				Err(mcp::Error::Authorization(req_id.unwrap(), resource_type, resource_name).into())
			},
			Err(UpstreamError::McpGuardrails {
				rej,
				was_tool_call,
				downstream_modern: modern,
			}) if req_id.is_some() => Err(
				mcp::Error::McpGuardrails {
					request_id: req_id.unwrap(),
					rej,
					was_tool_call,
					downstream_modern: modern,
				}
				.into(),
			),
			Err(UpstreamError::InvalidRequest(message)) if req_id.is_some() => {
				Err(mcp::Error::InvalidParams(req_id, message).into())
			},
			Err(UpstreamError::Unavailable(message)) if req_id.is_some() && downstream_modern => {
				Err(mcp::Error::Unavailable(req_id, message).into())
			},
			// TODO: this is too broad. We have a big tangle of errors to untangle though
			Err(e) => {
				let retryable =
					matches!(&e, UpstreamError::Http(ClientError::Proxy(p)) if p.is_retryable());
				Err(mcp::Error::SendError(req_id, e.to_string(), retryable).into())
			},
		}
	}

	async fn send_init_single(
		&self,
		ctx: IncomingRequestContext,
		mut init_request: InitializeRequest,
		service_name: &str,
	) -> Result<Response, UpstreamError> {
		let method: Strng = init_request.method.as_str().into();
		let (log, _) = mcp::handler::setup_request_log(&ctx);
		let session_id = (!self.synthetic).then(|| self.id.to_string());
		log.non_atomic_mutate(|l| {
			l.method_name = Some(method.clone());
			l.session_id = session_id;
		});

		self.strip_unsupported_client_capabilities(&mut init_request.params.capabilities, &ctx);
		self
			.relay
			.send_single(
				JsonRpcRequest::new(RequestId::Number(0), init_request.into()),
				ctx,
				service_name,
				Some(log),
			)
			.await
	}

	async fn send_initialized_notification_single(
		&self,
		ctx: IncomingRequestContext,
		service_name: &str,
	) -> Result<Response, UpstreamError> {
		let initialized = rmcp::model::InitializedNotification {
			method: Default::default(),
			extensions: Default::default(),
		};
		let method: Strng = initialized.method.as_str().into();
		let (log, _) = mcp::handler::setup_request_log(&ctx);
		let session_id = (!self.synthetic).then(|| self.id.to_string());
		log.non_atomic_mutate(|l| {
			l.method_name = Some(method.clone());
			l.session_id = session_id;
		});

		self
			.relay
			.send_notification_single(initialized.into(), ctx, service_name)
			.await
	}

	async fn send_internal(
		&mut self,
		mut ctx: IncomingRequestContext,
		message: ClientJsonRpcMessage,
	) -> Result<Response, UpstreamError> {
		// Sending a message entails fanning out the message to each upstream, and then aggregating the responses.
		// The responses may include any number of notifications on the same HTTP response, and then finish with the
		// response to the request.
		// To merge these, we use a MergeStream which will join all of the notifications together, and then apply
		// some per-request merge logic across all the responses.
		// For example, this may return [server1-notification, server2-notification, server2-notification, merge(server1-response, server2-response)].
		// It's very common to not have any notifications, though.
		match message {
			ClientJsonRpcMessage::Request(mut r) => {
				let method: Strng = r.request.method().into();
				let (log, cel) = mcp::handler::setup_request_log(&ctx);
				let session_id = (!self.synthetic).then(|| self.id.to_string());
				log.non_atomic_mutate(|l| {
					l.method_name = Some(method.clone());
					l.session_id = session_id;
				});
				self.strip_unsupported_client_capabilities_from_meta(&mut r.request, &ctx);
				match &mut r.request {
					ClientRequest::InitializeRequest(ir) => {
						self.strip_unsupported_client_capabilities(&mut ir.params.capabilities, &ctx);

						let pv = ir.params.protocol_version.clone();
						let res = Box::pin(
							self.relay.send_fanout(
								r,
								ctx,
								self
									.relay
									.merge_initialize(pv, self.relay.is_multiplexing()),
							),
						)
						.await;
						if let Some(id) = self.encode_id() {
							self.id = id;
						}
						res
					},
					ClientRequest::DiscoverRequest(_) => {
						Box::pin(self.relay.send_fanout(
							r,
							ctx,
							self.relay.merge_discover(self.relay.is_multiplexing()),
						))
						.await
					},
					ClientRequest::ListToolsRequest(_) => {
						Box::pin(
							self
								.relay
								.send_list(r, ctx, self.relay.merge_tools(), self.encoder.clone()),
						)
						.await
					},
					// TODO(keithmattix): should we forward pings or should we do our own independent pings
					// as heuristic for the connection pool (and handle client pings as a local reply from agentgateway)?
					ClientRequest::PingRequest(_) | ClientRequest::SetLevelRequest(_) => {
						Box::pin(self.relay.send_fanout(r, ctx, self.relay.merge_empty())).await
					},
					ClientRequest::SubscriptionsListenRequest(slr) => {
						// Per-target upstream filters are rebuilt from resource_subs, so the request's
						// URIs stay in the client's service+ form and are never sent upstream as-is.
						let client_filter = slr.params.notifications.clone();
						let mut resource_subs = Vec::new();
						for uri in slr
							.params
							.notifications
							.resource_subscriptions
							.as_deref()
							.unwrap_or_default()
						{
							let (service_name, upstream_uri) = self.relay.parse_resource_uri(uri)?;
							self.authorize_resource_request(service_name, &upstream_uri, &method, &log, &cel)?;
							resource_subs.push(ResourceSubscription {
								owner: service_name.to_string(),
								client_uri: uri.clone(),
								upstream_uri,
							});
						}
						Box::pin(
							self
								.relay
								.send_subscriptions_listen(r, ctx, client_filter, resource_subs),
						)
						.await
					},
					ClientRequest::ListPromptsRequest(_) => {
						Box::pin(
							self
								.relay
								.send_list(r, ctx, self.relay.merge_prompts(), self.encoder.clone()),
						)
						.await
					},
					ClientRequest::ListResourcesRequest(_) => {
						Box::pin(self.relay.send_list(
							r,
							ctx,
							self.relay.merge_resources(),
							self.encoder.clone(),
						))
						.await
					},
					ClientRequest::ListResourceTemplatesRequest(_) => {
						Box::pin(self.relay.send_list(
							r,
							ctx,
							self.relay.merge_resource_templates(),
							self.encoder.clone(),
						))
						.await
					},
					ClientRequest::CallToolRequest(ctr) => {
						let name = ctr.params.name.clone();
						// Propagate the client's `_meta` to the resolve list request so modern
						// (2026-07-28) upstreams that require the per-request envelope accept it.
						let resolve_meta = ctr
							.extensions
							.get::<RequestMetaObject>()
							.and_then(non_empty_meta);
						let (service_name, tool) = Box::pin(self.relay.resolve_resource_name(
							ResolveKind::Tool,
							&name,
							&ctx,
							resolve_meta,
						))
						.await?;
						let call_arguments = ctr.params.arguments.clone();
						log.non_atomic_mutate(|l| {
							l.set_tool(service_name.to_string(), tool.to_string());
							l.capture_call_arguments(call_arguments);
						});
						let tn = tool.to_string();
						ctr.params.name = tn.into();
						Box::pin(self.authorize_with_ctx(
							&service_name,
							&mcp::guardrails::methods::TOOLS_CALL,
							&mut ctr.params,
							&mut ctr.extensions,
							&mut ctx,
							rbac::ResourceType::Tool(rbac::ResourceId::new(
								service_name.to_string(),
								tool.to_string(),
							)),
							"tool",
							&name,
						))
						.await?;
						Box::pin(
							self
								.relay
								.send_single(r, ctx, &service_name, Some(log.clone())),
						)
						.await
					},
					ClientRequest::GetPromptRequest(gpr) => {
						let name = gpr.params.name.clone();
						// Propagate the client's `_meta` to the resolve list request so modern
						// (2026-07-28) upstreams that require the per-request envelope accept it.
						let resolve_meta = gpr
							.extensions
							.get::<RequestMetaObject>()
							.and_then(non_empty_meta);
						let (service_name, prompt) = Box::pin(self.relay.resolve_resource_name(
							ResolveKind::Prompt,
							&name,
							&ctx,
							resolve_meta,
						))
						.await?;
						log.non_atomic_mutate(|l| {
							l.set_prompt(service_name.to_string(), prompt.to_string());
						});
						gpr.params.name = prompt.to_string();
						Box::pin(self.authorize_with_ctx(
							&service_name,
							&mcp::guardrails::methods::PROMPTS_GET,
							&mut gpr.params,
							&mut gpr.extensions,
							&mut ctx,
							rbac::ResourceType::Prompt(rbac::ResourceId::new(
								service_name.to_string(),
								prompt.to_string(),
							)),
							"prompt",
							&name,
						))
						.await?;
						Box::pin(self.relay.send_single(r, ctx, &service_name, None)).await
					},
					ClientRequest::ReadResourceRequest(rrr) => {
						let uri = rrr.params.uri.clone();
						let (service_name, original_uri) = self.relay.parse_resource_uri(&uri)?;
						log.non_atomic_mutate(|l| {
							l.set_resource(service_name.to_string(), original_uri.to_string());
						});
						rrr.params.uri = original_uri.clone();
						Box::pin(self.authorize_with_ctx(
							service_name,
							&mcp::guardrails::methods::RESOURCES_READ,
							&mut rrr.params,
							&mut rrr.extensions,
							&mut ctx,
							rbac::ResourceType::Resource(rbac::ResourceId::new(
								service_name.to_string(),
								original_uri,
							)),
							"resource",
							&uri,
						))
						.await?;
						Box::pin(self.relay.send_single(r, ctx, service_name, None)).await
					},
					ClientRequest::SubscribeRequest(sr) => {
						let uri = sr.params.uri.clone();
						let (service_name, original_uri) = self.relay.parse_resource_uri(&uri)?;
						self.authorize_resource_request(service_name, &original_uri, &method, &log, &cel)?;
						sr.params.uri = original_uri;
						Box::pin(self.relay.send_single(r, ctx, service_name, None)).await
					},
					ClientRequest::UnsubscribeRequest(ur) => {
						let uri = ur.params.uri.clone();
						let (service_name, original_uri) = self.relay.parse_resource_uri(&uri)?;
						self.authorize_resource_request(service_name, &original_uri, &method, &log, &cel)?;
						ur.params.uri = original_uri;
						Box::pin(self.relay.send_single(r, ctx, service_name, None)).await
					},

					ClientRequest::GetTaskRequest(gtr) => {
						let (service_name, original_id) =
							mcp::handler::parse_task_id(&self.relay.upstreams, &gtr.params.task_id)?;
						gtr.params.task_id = original_id.clone();
						Box::pin(self.authorize_task_request(
							service_name,
							&original_id,
							&method,
							&mut gtr.params,
							&mut gtr.extensions,
							&mut ctx,
							&log,
						))
						.await?;
						Box::pin(self.relay.send_single(r, ctx, service_name, None)).await
					},
					ClientRequest::UpdateTaskRequest(utr) => {
						let (service_name, original_id) =
							mcp::handler::parse_task_id(&self.relay.upstreams, &utr.params.task_id)?;
						utr.params.task_id = original_id.clone();
						Box::pin(self.authorize_task_request(
							service_name,
							&original_id,
							&method,
							&mut utr.params,
							&mut utr.extensions,
							&mut ctx,
							&log,
						))
						.await?;
						Box::pin(self.relay.send_single(r, ctx, service_name, None)).await
					},
					ClientRequest::CancelTaskRequest(ctr) => {
						let (service_name, original_id) =
							mcp::handler::parse_task_id(&self.relay.upstreams, &ctr.params.task_id)?;
						ctr.params.task_id = original_id.clone();
						Box::pin(self.authorize_task_request(
							service_name,
							&original_id,
							&method,
							&mut ctr.params,
							&mut ctr.extensions,
							&mut ctx,
							&log,
						))
						.await?;
						Box::pin(self.relay.send_single(r, ctx, service_name, None)).await
					},
					ClientRequest::ListSkillsRequest(_) => {
						Box::pin(
							self
								.relay
								.send_list(r, ctx, self.relay.merge_skills(), self.encoder.clone()),
						)
						.await
					},
					ClientRequest::GetSkillRequest(req) => {
						let client_uri = req.params.uri.clone();
						let (service_name, uri) = self.relay.parse_resource_uri(&client_uri)?;
						req.params.uri = uri.clone();
						log.non_atomic_mutate(|l| {
							l.set_resource(service_name.to_string(), uri.clone());
						});
						Box::pin(self.authorize_with_ctx(
							service_name,
							&method,
							&mut req.params,
							&mut req.extensions,
							&mut ctx,
							rbac::ResourceType::Resource(rbac::ResourceId::new(
								service_name.to_string(),
								uri.clone(),
							)),
							"resource",
							&client_uri,
						))
						.await?;
						Box::pin(self.relay.send_single(r, ctx, service_name, None)).await
					},
					ClientRequest::ReadResourceDirectoryRequest(req) => {
						let client_uri = req.params.uri.clone();
						let (service_name, uri) = self.relay.parse_resource_uri(&client_uri)?;
						req.params.uri = uri.clone();
						log.non_atomic_mutate(|l| {
							l.set_resource(service_name.to_string(), uri.clone());
						});
						Box::pin(self.authorize_with_ctx(
							service_name,
							&method,
							&mut req.params,
							&mut req.extensions,
							&mut ctx,
							rbac::ResourceType::Resource(rbac::ResourceId::new(
								service_name.to_string(),
								uri.clone(),
							)),
							"resource",
							&client_uri,
						))
						.await?;
						Box::pin(self.relay.send_single(r, ctx, service_name, None)).await
					},
					ClientRequest::CustomRequest(_) if method.starts_with("events/") => {
						if !mcp::handler::ctx_downstream_modern(&ctx) {
							return Err(UpstreamError::InvalidMethod(method.to_string()));
						}
						Box::pin(self.send_event(r, ctx, method, log)).await
					},
					ClientRequest::CustomRequest(_) => {
						let method = r.request.method();
						if mcp::is_known_client_request_method(method) {
							Err(UpstreamError::InvalidRequest(format!(
								"invalid params for method: {method}"
							)))
						} else {
							Err(UpstreamError::InvalidMethod(method.to_string()))
						}
					},
					ClientRequest::CompleteRequest(cr) => match &cr.params.r#ref {
						Reference::Prompt(prompt) => {
							let name = prompt.name.clone();
							// Propagate the client's `_meta` to the resolve list request so modern
							// (2026-07-28) upstreams that require the per-request envelope accept it.
							let resolve_meta = cr
								.extensions
								.get::<RequestMetaObject>()
								.and_then(non_empty_meta);
							let (service_name, prompt_name) = Box::pin(self.authorize_prompt_request(
								&name,
								&method,
								&log,
								&cel,
								&ctx,
								resolve_meta,
							))
							.await?;
							cr.params.r#ref = Reference::for_prompt(prompt_name.to_string());
							Box::pin(self.relay.send_single(r, ctx, &service_name, None)).await
						},
						Reference::Resource(resource) => {
							let uri = resource.uri.clone();
							let (service_name, original_uri) = self.relay.parse_resource_uri(&uri)?;
							self.authorize_resource_request(service_name, &original_uri, &method, &log, &cel)?;
							cr.params.r#ref = Reference::for_resource(original_uri);
							Box::pin(self.relay.send_single(r, ctx, service_name, None)).await
						},
						_ => Err(UpstreamError::InvalidMethod(method.to_string())),
					},
					_ => Err(UpstreamError::InvalidMethod(method.to_string())),
				}
			},
			ClientJsonRpcMessage::Notification(r) => {
				let method = match &r.notification {
					ClientNotification::CancelledNotification(r) => r.method.as_str(),
					ClientNotification::ProgressNotification(r) => r.method.as_str(),
					ClientNotification::InitializedNotification(r) => r.method.as_str(),
					ClientNotification::RootsListChangedNotification(r) => r.method.as_str(),
					ClientNotification::CustomNotification(r) => r.method.as_str(),
					_ => "unknown",
				};
				let (log, _cel) = mcp::handler::setup_request_log(&ctx);
				let session_id = (!self.synthetic).then(|| self.id.to_string());
				log.non_atomic_mutate(|l| {
					l.method_name = Some(method.into());
					l.session_id = session_id;
				});
				// TODO: the notification needs to be fanned out in some cases and sent to a single one in others
				// however, we don't have a way to map to the correct service yet
				Box::pin(self.relay.send_notification(r, ctx)).await
			},

			ClientJsonRpcMessage::Response(_) | ClientJsonRpcMessage::Error(_) => {
				let (log, _cel) = mcp::handler::setup_request_log(&ctx);
				let session_id = (!self.synthetic).then(|| self.id.to_string());
				log.non_atomic_mutate(|l| {
					l.session_id = session_id;
				});
				Box::pin(self.relay.send_client_response(message, ctx)).await
			},
		}
	}

	async fn send_event(
		&self,
		mut r: JsonRpcRequest<ClientRequest>,
		mut ctx: IncomingRequestContext,
		method: Strng,
		log: AsyncLog<mcp::MCPInfo>,
	) -> Result<Response, UpstreamError> {
		let ClientRequest::CustomRequest(req) = &mut r.request else {
			unreachable!()
		};
		let error = |code, message: &'static str, data| {
			let error = rmcp::ErrorData::new(rmcp::model::ErrorCode(code), message, data);
			mcp::handler::messages_to_response(
				r.id.clone(),
				Messages::from(ServerJsonRpcMessage::error(error, Some(r.id.clone()))),
				Some(log.clone()),
				true,
				None,
			)
		};
		match method.as_str() {
			events::LIST => {
				return self
					.relay
					.send_paginated(
						r,
						ctx,
						self.relay.merge_events(self.encoder.clone()),
						&self.encoder,
					)
					.await;
			},
			events::SUBSCRIBE | events::UNSUBSCRIBE => {
				return error(
					-32026,
					"Webhook delivery is unsupported",
					Some(serde_json::json!({"feature":"deliveryMode","value":"webhook"})),
				);
			},
			events::POLL | events::STREAM => {},
			_ => return Err(UpstreamError::InvalidMethod(method.to_string())),
		}
		let invalid = || UpstreamError::InvalidRequest(format!("invalid params for method: {method}"));
		let mut params: events::EventParams =
			serde_json::from_value(req.params.take().ok_or_else(invalid)?).map_err(|_| invalid())?;
		if params.name.is_empty() {
			return Err(invalid());
		}
		let client_name = params.name;
		let (target, name) = match self
			.relay
			.resolve_resource_name(ResolveKind::Event, &client_name, &ctx, Some(req.get_meta()))
			.await
		{
			Ok(resolved) => resolved,
			Err(UpstreamError::InvalidRequest(_)) => return error(-32023, "Unknown event", None),
			Err(e) => return Err(e),
		};
		params.name = name.to_string();
		log.non_atomic_mutate(|l| l.set_event(target.to_string(), name.to_string()));
		self
			.authorize_with_ctx(
				&target,
				&method,
				&mut params,
				&mut req.extensions,
				&mut ctx,
				rbac::ResourceType::Event(rbac::ResourceId::new(target.to_string(), name.to_string())),
				"event",
				&client_name,
			)
			.await?;
		if params.name != name || name.is_empty() {
			return Err(invalid());
		}
		req.params = Some(serde_json::to_value(params).map_err(ClientError::new)?);
		self.relay.send_single(r, ctx, &target, Some(log)).await
	}

	fn strip_unsupported_client_capabilities(
		&self,
		capabilities: &mut rmcp::model::ClientCapabilities,
		ctx: &IncomingRequestContext,
	) {
		if !mcp::handler::ctx_downstream_modern(ctx) {
			// Legacy clients require reverse JSON-RPC routing for these capabilities.
			capabilities.roots = None;
			capabilities.sampling = None;
			capabilities.elicitation = None;
			// Tasks and Events require modern protocol versions.
			if let Some(extensions) = capabilities.extensions.as_mut() {
				extensions.remove(rmcp::model::TASKS_EXTENSION_ID);
				extensions.remove(events::EXTENSION);
				if extensions.is_empty() {
					capabilities.extensions = None;
				}
			}
		}
	}

	fn strip_unsupported_client_capabilities_from_meta<
		T: GetMeta<Metadata = rmcp::model::RequestMetaObject>,
	>(
		&self,
		message: &mut T,
		ctx: &IncomingRequestContext,
	) {
		let Some(mut capabilities) = message.get_meta().client_capabilities() else {
			return;
		};
		self.strip_unsupported_client_capabilities(&mut capabilities, ctx);
		message.get_meta_mut().set_client_capabilities(capabilities);
	}
}

/// Return a reference to `meta` if it carries at least one key, or `None` if empty.
///
/// Used to avoid propagating an empty `_meta` envelope onto gateway-internal resolve
/// requests: legacy clients and modern clients with no envelope both yield an empty
/// `RequestMetaObject`, and forwarding that adds no value.
fn non_empty_meta(meta: &RequestMetaObject) -> Option<&RequestMetaObject> {
	if meta.0.0.is_empty() {
		None
	} else {
		Some(meta)
	}
}

#[derive(Debug)]
pub struct SessionManager {
	encoder: http::sessionpersistence::Encoder,
	sessions: Arc<RwLock<HashMap<String, SessionEntry>>>,
	idle_reaper: OnceLock<tokio::task::AbortHandle>,
}

fn session_id() -> Arc<str> {
	uuid::Uuid::new_v4().to_string().into()
}

/// The caller's `standardAttributes.user`, or `None` if it does not resolve to a value.
fn caller_identity(
	client: &PolicyClient,
	ctx: &IncomingRequestContext,
) -> Option<serde_json::Value> {
	let attributes = client.inputs.cfg.logging.standard_attributes.load();
	let executor = ctx.executor();
	let user = attributes.eval_user(&executor)?.json().ok()?;
	(!user.is_null() && user != "").then_some(user)
}

/// A session with an owner is unknown to every other caller.
fn check_owner(
	owner: &Option<serde_json::Value>,
	client: &PolicyClient,
	ctx: &IncomingRequestContext,
) -> Result<(), mcp::Error> {
	if owner.is_some() && *owner != caller_identity(client, ctx) {
		return Err(mcp::Error::UnknownSession);
	}
	Ok(())
}

impl SessionManager {
	pub fn new(encoder: http::sessionpersistence::Encoder) -> Arc<Self> {
		Arc::new(Self {
			encoder,
			sessions: Arc::new(RwLock::new(HashMap::new())),
			idle_reaper: OnceLock::new(),
		})
	}

	pub fn ensure_idle_running(&self) {
		self
			.idle_reaper
			.get_or_init(|| tokio::spawn(run_idle_reaper(self.sessions.clone())).abort_handle());
	}

	pub fn get_session(
		&self,
		id: &str,
		builder: RelayInputs,
		ctx: &IncomingRequestContext,
	) -> Result<Option<Session>, mcp::Error> {
		let mut sessions = self.sessions.write().expect("poisoned");
		let Some(entry) = sessions.get_mut(id) else {
			return Ok(None);
		};
		check_owner(&entry.session.owner, &builder.client, ctx)?;
		if entry.backend_id != builder.backend_id
			|| !entry
				.session
				.relay
				.upstreams
				.conditions_match(&builder.backend, ctx)
		{
			return Ok(None);
		}
		entry.last_access = Instant::now();
		entry.session = entry.session.clone().with_inputs(builder, ctx)?;
		Ok(Some(entry.session.clone()))
	}

	pub fn get_or_resume_session(
		&self,
		id: &str,
		builder: RelayInputs,
		ctx: &IncomingRequestContext,
	) -> Result<Option<Session>, mcp::Error> {
		if let Some(s) = self.sessions.write().expect("poisoned").get_mut(id) {
			check_owner(&s.session.owner, &builder.client, ctx)?;
			if s.backend_id != builder.backend_id
				|| !s
					.session
					.relay
					.upstreams
					.conditions_match(&builder.backend, ctx)
			{
				return Ok(None);
			}
			s.last_access = Instant::now();
			s.session = s.session.clone().with_inputs(builder, ctx)?;
			return Ok(Some(s.session.clone()));
		}
		let idle_ttl = builder.backend.session_idle_ttl;
		let backend_id = builder.backend_id.clone();
		let d = http::sessionpersistence::SessionState::decode(id, &self.encoder)
			.map_err(|_| mcp::Error::UnknownSession)?;
		let http::sessionpersistence::SessionState::MCP(state) = d else {
			return Ok(None);
		};
		check_owner(&state.owner, &builder.client, ctx)?;
		if state
			.backend
			.as_ref()
			.is_some_and(|b| *b != backend_id.to_string())
		{
			return Ok(None);
		}
		let relay = builder.build(ctx, None)?;
		if let Err(err) = relay.set_sessions(state.sessions) {
			warn!("failed to resume session: {err}");
			return Ok(None);
		}

		let session = Session {
			id: id.into(),
			relay: Arc::new(relay),
			tx: None,
			synthetic: false,
			owner: state.owner,
			encoder: self.encoder.clone(),
		};
		if session.has_connection_teardown() {
			self.insert_session(backend_id, session.clone(), idle_ttl);
		}
		Ok(Some(session))
	}

	/// create_session establishes an MCP session.
	pub fn create_session(&self, relay: Relay, ctx: &IncomingRequestContext) -> Session {
		let id = session_id();

		// Do NOT insert yet
		Session {
			id: id.clone(),
			owner: caller_identity(&relay.policy_client, ctx),
			relay: Arc::new(relay),
			tx: None,
			synthetic: false,
			encoder: self.encoder.clone(),
		}
	}

	pub fn insert_session(&self, backend_id: ResourceName, sess: Session, idle_ttl: Duration) {
		let mut sm = self.sessions.write().expect("write lock");
		sm.insert(
			sess.id.to_string(),
			SessionEntry {
				session: sess,
				backend_id,
				last_access: Instant::now(),
				idle_ttl,
			},
		);
	}

	/// create_stateless_session creates a session for stateless mode.
	/// Unlike create_session, this does NOT register the session in the session manager.
	/// The caller is responsible for calling session.delete_session() when done
	/// to clean up upstream resources (e.g., stdio processes).
	pub fn create_stateless_session(&self, relay: Relay) -> Session {
		let id = session_id();
		Session {
			id,
			relay: Arc::new(relay),
			tx: None,
			synthetic: true,
			owner: None,
			encoder: self.encoder.clone(),
		}
	}

	/// create_legacy_session establishes a legacy SSE session.
	/// These will have the ability to send messages to them via a channel.
	pub fn create_legacy_session(
		&self,
		backend_id: ResourceName,
		relay: Relay,
		idle_ttl: Duration,
		ctx: &IncomingRequestContext,
	) -> (Session, Receiver<ServerJsonRpcMessage>) {
		let (tx, rx) = tokio::sync::mpsc::channel(64);
		let id = session_id();
		let sess = Session {
			id: id.clone(),
			owner: caller_identity(&relay.policy_client, ctx),
			relay: Arc::new(relay),
			tx: Some(tx),
			synthetic: false,
			encoder: self.encoder.clone(),
		};
		let mut sm = self.sessions.write().expect("write lock");
		sm.insert(
			id.to_string(),
			SessionEntry {
				session: sess.clone(),
				backend_id,
				last_access: Instant::now(),
				idle_ttl,
			},
		);
		(sess, rx)
	}

	/// Deletion is best effort: upstream failures are not reported to the client, and a target
	/// that fails to close keeps its upstream session until that target's own idle timeout.
	pub async fn delete_session(
		&self,
		id: &str,
		builder: RelayInputs,
		parts: Parts,
	) -> Result<Option<Response>, mcp::Error> {
		let ctx = IncomingRequestContext::new(&parts);
		// Resume so a replica that never saw the session still closes its upstream sessions.
		let Some(sess) = self.get_or_resume_session(id, builder, &ctx)? else {
			return Ok(None);
		};
		self.sessions.write().expect("write lock").remove(id);
		Ok(sess.delete_session(parts).await.ok())
	}
}

impl Drop for SessionManager {
	fn drop(&mut self) {
		if let Some(abort) = self.idle_reaper.take() {
			abort.abort();
		}
	}
}

async fn run_idle_reaper(sessions: Arc<RwLock<HashMap<String, SessionEntry>>>) {
	let mut ticker = tokio::time::interval(SESSION_REAP_INTERVAL);
	ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
	loop {
		ticker.tick().await;
		reap_expired_entries(&sessions);
	}
}

fn reap_expired_entries(sessions: &Arc<RwLock<HashMap<String, SessionEntry>>>) {
	let now = Instant::now();
	let mut guard = sessions.write().expect("write lock");
	let pre = guard.len();
	guard.retain(|_, entry| now.duration_since(entry.last_access) < entry.idle_ttl);
	let post = guard.len();
	if post < pre {
		tracing::debug!("reaped {} sessions", pre - post);
	}
}

#[derive(Debug, Clone)]
pub struct SessionDropper {
	sm: Arc<SessionManager>,
	s: Option<(Session, Parts)>,
}

/// Dropper returns a handle that, when dropped, removes the session
pub fn dropper(sm: Arc<SessionManager>, s: Session, parts: Parts) -> SessionDropper {
	SessionDropper {
		sm,
		s: Some((s, parts)),
	}
}

impl Drop for SessionDropper {
	fn drop(&mut self) {
		let Some((s, parts)) = self.s.take() else {
			return;
		};
		let mut sm = self.sm.sessions.write().expect("write lock");
		debug!("delete session {}", s.id);
		sm.remove(s.id.as_ref());
		tokio::task::spawn(async move { s.delete_session(parts).await });
	}
}

pub(crate) fn sse_stream_response(
	stream: impl futures::Stream<Item = ServerSseMessage> + Send + 'static,
	keep_alive: Option<Duration>,
) -> Response {
	use futures::StreamExt;
	let stream = SseBody::new(stream.map(|message| {
		let data = serde_json::to_string(&message.message).expect("valid message");
		let mut sse = Sse::default().event("message").data(data);
		sse.id = message.event_id;
		Result::<Sse, Infallible>::Ok(sse)
	}));
	let stream = match keep_alive {
		Some(duration) => {
			http::Body::new(stream.with_keep_alive::<TokioSseTimer>(KeepAlive::new().interval(duration)))
		},
		None => http::Body::new(stream),
	};
	::http::Response::builder()
		.status(StatusCode::OK)
		.header(http::header::CONTENT_TYPE, EVENT_STREAM_MIME_TYPE)
		.header(http::header::CACHE_CONTROL, "no-cache")
		.body(stream)
		.expect("valid response")
}

pin_project_lite::pin_project! {
		struct TokioSseTimer {
				#[pin]
				sleep: tokio::time::Sleep,
		}
}
impl Future for TokioSseTimer {
	type Output = ();

	fn poll(
		self: std::pin::Pin<&mut Self>,
		cx: &mut std::task::Context<'_>,
	) -> std::task::Poll<Self::Output> {
		let this = self.project();
		this.sleep.poll(cx)
	}
}
impl sse_stream::Timer for TokioSseTimer {
	fn from_duration(duration: Duration) -> Self {
		Self {
			sleep: tokio::time::sleep(duration),
		}
	}

	fn reset(self: std::pin::Pin<&mut Self>, when: std::time::Instant) {
		let this = self.project();
		this.sleep.reset(tokio::time::Instant::from_std(when));
	}
}

fn get_client_info() -> ClientConfig {
	let mut client_info = ClientConfig::default();
	client_info.protocol_version = ProtocolVersion::V_2025_11_25;
	client_info.capabilities = rmcp::model::ClientCapabilities::default();
	client_info.client_info =
		Implementation::new("agentgateway", BuildInfo::new().version.to_string());
	client_info
}
