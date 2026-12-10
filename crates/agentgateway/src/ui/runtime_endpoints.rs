//! Where a browser showing the UI reaches the LLM and MCP surfaces.

use serde::Serialize;
use serde_json::Value;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RuntimeEndpoints {
	#[serde(skip_serializing_if = "Option::is_none")]
	llm: Option<Endpoint>,
	#[serde(skip_serializing_if = "Option::is_none")]
	mcp: Option<Endpoint>,
}

#[derive(Serialize)]
#[serde(
	tag = "kind",
	rename_all = "camelCase",
	rename_all_fields = "camelCase"
)]
enum Endpoint {
	/// Served by the listener that serves the UI, below `ui.basePath`.
	SameOrigin { base_path: String },
	/// Served on another port of the host the UI was loaded from.
	Listener { port: u16, scheme: &'static str },
}

struct Listener {
	reference: String,
	port: u16,
	hostname: Option<String>,
	scheme: &'static str,
}

/// Resolves the endpoints from the effective config. A surface the config does not set has none.
pub(super) fn endpoints(config: &Value) -> RuntimeEndpoints {
	let ui = &config["ui"];
	let ui_listeners = listeners(config, ui, true);
	let endpoint = |section: &str, default_port: u16, tls: bool| {
		let surface = &config[section];
		if surface.is_null() {
			return None;
		}
		// Without its own port or TLS, a surface is served by the default gateway.
		let bound = listeners(config, surface, surface["port"].is_null() && !tls);
		let same_origin = bound.iter().any(|listener| {
			ui_listeners
				.iter()
				.any(|ui| ui.reference == listener.reference)
		});
		if same_origin {
			// The proxy strips ui.basePath for everything on the UI's listener, not just the UI.
			return Some(Endpoint::SameOrigin {
				base_path: ui["basePath"].as_str().unwrap_or_default().to_owned(),
			});
		}
		Some(match bound.first() {
			Some(listener) => Endpoint::Listener {
				port: listener.port,
				scheme: listener.scheme,
			},
			None => Endpoint::Listener {
				port: port(&surface["port"]).unwrap_or(default_port),
				scheme: if tls { "https" } else { "http" },
			},
		})
	};
	RuntimeEndpoints {
		llm: endpoint("llm", 4000, !config["llm"]["tls"].is_null()),
		mcp: endpoint("mcp", 3000, false),
	}
}

/// The port, scheme and hostname (unless a wildcard) of the first gateway listener the UI is attached to.
pub(super) fn ui_listener(config: &Value) -> Option<(u16, &'static str, Option<String>)> {
	listeners(config, &config["ui"], true)
		.into_iter()
		.next()
		.map(|listener| (listener.port, listener.scheme, listener.hostname))
}

fn port(value: &Value) -> Option<u16> {
	value.as_u64().and_then(|port| u16::try_from(port).ok())
}

/// Expands a surface's `gateways` references (`gateway` or `gateway/listener`) into listeners.
fn listeners(config: &Value, surface: &Value, implicit_default: bool) -> Vec<Listener> {
	if surface.is_null() {
		return Vec::new();
	}
	let refs = &surface["gateways"];
	let mut refs: Vec<&str> = match refs.as_array() {
		Some(refs) => refs.iter().filter_map(Value::as_str).collect(),
		None => refs.as_str().into_iter().collect(),
	};
	if refs.is_empty() && implicit_default {
		refs.push("default");
	}
	let mut listeners = Vec::new();
	for reference in refs {
		let (name, selected) = reference
			.split_once('/')
			.map_or((reference, None), |(name, listener)| (name, Some(listener)));
		let gateway = &config["gateways"][name];
		let Some(port) = port(&gateway["port"]) else {
			continue;
		};
		let mut push_listener = |reference: String, listener: &Value| {
			let scheme = match listener["protocol"].as_str() {
				Some("HTTP") => "http",
				Some("HTTPS") => "https",
				// TCP and TLS listeners do not serve the HTTP surfaces.
				Some(_) => return,
				None if listener["tls"].is_null() => "http",
				None => "https",
			};
			listeners.push(Listener {
				reference,
				port,
				hostname: listener["hostname"]
					.as_str()
					.filter(|host| !host.starts_with('*'))
					.map(str::to_owned),
				scheme,
			});
		};
		match gateway["listeners"]
			.as_array()
			.filter(|items| !items.is_empty())
		{
			Some(items) => {
				for (index, listener) in items.iter().enumerate() {
					let fallback = format!("listener{index}");
					let listener_name = listener["name"].as_str().unwrap_or(&fallback);
					if selected.is_none_or(|selected| selected == listener_name) {
						push_listener(format!("{name}/{listener_name}"), listener);
					}
				}
			},
			// A gateway without listeners is a single listener of its own.
			None => push_listener(name.to_owned(), gateway),
		}
	}
	listeners
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	fn resolve(config: Value) -> Value {
		serde_json::to_value(endpoints(&config)).unwrap()
	}

	#[test]
	fn unset_surfaces_have_no_endpoint() {
		assert_eq!(resolve(json!({})), json!({}));
	}

	#[test]
	fn surfaces_default_to_their_own_port() {
		assert_eq!(
			resolve(json!({ "llm": {}, "mcp": {} })),
			json!({
				"llm": { "kind": "listener", "port": 4000, "scheme": "http" },
				"mcp": { "kind": "listener", "port": 3000, "scheme": "http" }
			})
		);
		assert_eq!(
			resolve(json!({ "llm": { "port": 4443, "tls": {} }, "mcp": { "port": 3001 } })),
			json!({
				"llm": { "kind": "listener", "port": 4443, "scheme": "https" },
				"mcp": { "kind": "listener", "port": 3001, "scheme": "http" }
			})
		);
	}

	#[test]
	fn surfaces_follow_their_gateway() {
		assert_eq!(
			resolve(json!({
				"gateways": {
					"default": { "port": 8080 },
					"traffic": { "port": 9443, "listeners": [{ "name": "secure", "protocol": "HTTPS" }] }
				},
				"llm": { "gateways": "traffic/secure" },
				// Has its own port, so the default gateway does not apply.
				"mcp": { "port": 3001 }
			})),
			json!({
				"llm": { "kind": "listener", "port": 9443, "scheme": "https" },
				"mcp": { "kind": "listener", "port": 3001, "scheme": "http" }
			})
		);
	}

	#[test]
	fn surfaces_sharing_the_ui_listener_are_same_origin() {
		assert_eq!(
			resolve(json!({
				"gateways": {
					"default": { "port": 8080, "listeners": [{ "protocol": "HTTP" }] },
					"traffic": { "port": 9443, "listeners": [{ "name": "secure", "tls": {} }] }
				},
				"llm": { "gateways": ["traffic"] },
				"mcp": {},
				"ui": { "gateways": "default/listener0", "basePath": "/gateway" }
			})),
			json!({
				"llm": { "kind": "listener", "port": 9443, "scheme": "https" },
				"mcp": { "kind": "sameOrigin", "basePath": "/gateway" }
			})
		);
	}
}
