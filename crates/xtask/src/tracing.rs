use std::fmt::Write;

use agentgateway::telemetry::trace_attributes::{RequestKind, SpanAttribute, span_attributes};
use anyhow::Result;

pub fn generate_tracing() -> Result<()> {
	let runtime = tokio::runtime::Builder::new_current_thread()
		.enable_all()
		.build()?;
	let attributes = runtime.block_on(span_attributes())?;

	let mut markdown = String::from(
		"# Trace span attributes\n\nAttributes on the request span with `otelAttributeNames: latest`. An attribute is set only when the request has a value for it. The legacy name is emitted with `otelAttributeNames: legacy`, the default, and both with `duplicate`.\n",
	);
	for kind in [
		RequestKind::Common,
		RequestKind::Llm,
		RequestKind::Mcp,
		RequestKind::A2a,
		RequestKind::Substrate,
	] {
		let group: Vec<_> = attributes.iter().filter(|a| a.kind == kind).collect();
		if group.is_empty() {
			continue;
		}
		writeln!(
			markdown,
			"\n## {}\n\n| Attribute | Legacy name | Condition |\n| --- | --- | --- |",
			kind.title()
		)?;
		for attribute in group {
			writeln!(
				markdown,
				"| `{}` | {} | {} |",
				attribute.name,
				if attribute.legacy_names.is_empty() {
					"—".to_string()
				} else {
					attribute
						.legacy_names
						.iter()
						.map(|name| format!("`{name}`"))
						.collect::<Vec<_>>()
						.join(", ")
				},
				attribute.condition.unwrap_or("—")
			)?;
		}
	}

	let xtask_path = std::env::var("CARGO_MANIFEST_DIR")?;
	fs_err::write(format!("{xtask_path}/../../schema/tracing.md"), markdown)?;
	fs_err::write(
		format!("{xtask_path}/../../schema/tracing.json"),
		live_check_samples(&attributes)?,
	)?;
	Ok(())
}

/// Weaver `live-check` samples: one server span carrying every attribute a synthetic request
/// exported.
fn live_check_samples(attributes: &[SpanAttribute]) -> Result<String> {
	let attributes: Vec<_> = attributes
		.iter()
		.filter_map(|a| Some(serde_json::json!({"name": a.name, "type": a.value_type?})))
		.collect();
	let samples = serde_json::json!([{
		"span": {"name": "request", "kind": "server", "attributes": attributes}
	}]);
	Ok(serde_json::to_string_pretty(&samples)? + "\n")
}
