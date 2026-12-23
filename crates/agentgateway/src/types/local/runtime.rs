//! Where a browser showing the UI reaches the LLM and MCP surfaces.

use serde::Serialize;

use super::{
	DEFAULT_LLM_PORT, DEFAULT_MCP_PORT, GatewayRouteKind, LocalGatewayReference,
	LocalGatewayReferences, LocalLLMConfig, LocalSimpleMcpConfig, LocalUIConfig, Strng,
};
use crate::ui::client_setup::ClientSetup;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RuntimeConfigInfo {
	llm: bool,
	mcp: bool,
	/// Whether the config has a `ui` section.
	ui: bool,
	traffic: bool,
	binds: bool,
	/// Whether `config.database` is set.
	database: bool,
	endpoints: RuntimeEndpoints,
	#[serde(skip)]
	pub(crate) client_setup: Option<ClientSetup>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeEndpoints {
	#[serde(skip_serializing_if = "Option::is_none")]
	llm: Option<Endpoint>,
	#[serde(skip_serializing_if = "Option::is_none")]
	mcp: Option<Endpoint>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(
	tag = "kind",
	rename_all = "camelCase",
	rename_all_fields = "camelCase"
)]
enum Endpoint {
	/// Served by the UI listener under `ui.basePath` and any surface path prefix.
	SameOrigin { base_path: String, port: u16 },
	/// Served on another port of the host the UI was loaded from.
	Listener { port: u16, scheme: &'static str },
}

impl RuntimeConfigInfo {
	pub(super) fn from_converted(
		binds: bool,
		traffic: bool,
		database: bool,
		llm: Option<&LocalLLMConfig>,
		mcp: Option<&LocalSimpleMcpConfig>,
		ui: Option<&LocalUIConfig>,
		gateway_refs: &LocalGatewayReferences,
	) -> Self {
		let http_listeners = |refs: &[Strng]| -> Vec<&LocalGatewayReference> {
			refs
				.iter()
				.filter_map(|reference| gateway_refs.get(reference))
				.flatten()
				.filter(|resolved| resolved.kind == GatewayRouteKind::Http)
				.collect()
		};
		let ui_listeners = ui
			.map(|ui| http_listeners(&ui.gateways))
			.unwrap_or_default();
		let endpoint = |refs: &[Strng], port: u16, tls: bool, prefix: &str| {
			let bound = http_listeners(refs);
			if let Some(listener) = bound.iter().find(|listener| {
				ui_listeners
					.iter()
					.any(|ui| ui.listener == listener.listener)
			}) {
				let mut base_path = ui.and_then(|ui| ui.base_path.clone()).unwrap_or_default();
				base_path.push_str(prefix.trim_end_matches('/'));
				return Endpoint::SameOrigin {
					base_path,
					port: listener.port,
				};
			}
			let (port, tls) = bound
				.first()
				.map(|listener| (listener.port, listener.tls))
				.unwrap_or((port, tls));
			Endpoint::Listener {
				port,
				scheme: if tls { "https" } else { "http" },
			}
		};
		Self {
			client_setup: None,
			llm: llm.is_some(),
			mcp: mcp.is_some(),
			ui: ui.is_some(),
			traffic,
			binds,
			database,
			endpoints: RuntimeEndpoints {
				llm: llm.map(|llm| {
					endpoint(
						&llm.gateways,
						llm.port.unwrap_or(DEFAULT_LLM_PORT),
						llm.tls.is_some(),
						&llm.path_prefix,
					)
				}),
				mcp: mcp.map(|mcp| {
					endpoint(
						&mcp.gateways,
						mcp.port.unwrap_or(DEFAULT_MCP_PORT),
						false,
						"",
					)
				}),
			},
		}
	}
}
