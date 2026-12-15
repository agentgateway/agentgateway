use serde_json::{Value, json};

/// Rewrite the JSON Schema keywords that `parametersJsonSchema` accepts but does not enforce:
/// `allOf` is flattened into its parent and `const` becomes a single-value `enum`.
pub fn normalize(schema: &Value) -> Value {
	let mut defs = serde_json::Map::new();
	for key in ["$defs", "definitions"] {
		if let Some(Value::Object(d)) = schema.get(key) {
			defs.extend(d.clone());
		}
	}
	let mut out = schema.clone();
	normalize_schema_node(&mut out, &defs, &mut Vec::new());
	for key in ["$defs", "definitions"] {
		if let Some(Value::Object(children)) = out.get_mut(key) {
			for (name, v) in children.iter_mut() {
				normalize_schema_node(v, &defs, &mut vec![name.clone()]);
			}
		}
	}
	out
}

/// `chain` holds the `$defs` names inlined on the path from the root to `node`.
fn normalize_schema_node(
	node: &mut Value,
	defs: &serde_json::Map<String, Value>,
	chain: &mut Vec<String>,
) {
	let Value::Object(map) = node else { return };
	let chain_len = chain.len();

	// `properties` is unioned by name and `required` is unioned; every other key is first-wins,
	// with the parent's own keys ahead of any member's. A `$ref` that collides with the parent's
	// stays in `allOf`. Members' own `allOf`s are appended to the parent's, so loop until none is
	// left.
	let mut unmerged = Vec::new();
	while let Some(Value::Array(members)) = map.remove("allOf") {
		// A lone member keeps its `$ref` unless the parent has one. Otherwise members can only be
		// merged by inlining their targets. A target already inlined into this node is dropped; one
		// inlined further up `chain` is recursive and stays a `$ref`.
		let inline_refs = members.len() > 1 || map.contains_key("$ref");
		for mut m in members {
			while inline_refs
				&& let Some(name) = m
					.get("$ref")
					.and_then(Value::as_str)
					.and_then(|r| {
						r.strip_prefix("#/$defs/")
							.or_else(|| r.strip_prefix("#/definitions/"))
					})
					.map(str::to_string)
				&& let Value::Object(mm) = &mut m
			{
				if chain[chain_len..].contains(&name) {
					mm.remove("$ref");
					break;
				}
				if chain.contains(&name) {
					break;
				}
				let Some(Value::Object(target)) = defs.get(&name) else {
					break;
				};
				mm.remove("$ref");
				for (k, v) in target {
					mm.entry(k.clone()).or_insert_with(|| v.clone());
				}
				chain.push(name);
			}
			let Value::Object(mm) = m else { continue };
			for (k, v) in mm {
				if k == "properties"
					&& let Value::Object(src) = v
				{
					if let Value::Object(dst) = map.entry("properties").or_insert_with(|| json!({})) {
						for (pk, pv) in src {
							dst.entry(pk).or_insert(pv);
						}
					}
				} else if k == "required"
					&& let Value::Array(src) = v
				{
					if let Value::Array(dst) = map.entry("required").or_insert_with(|| json!([])) {
						for item in src {
							if !dst.contains(&item) {
								dst.push(item);
							}
						}
					}
				} else if k == "allOf"
					&& let Value::Array(src) = v
				{
					if let Value::Array(dst) = map.entry("allOf").or_insert_with(|| json!([])) {
						dst.extend(src);
					}
				} else if k == "$ref" && map.get("$ref").is_some_and(|r| r != &v) {
					unmerged.push(json!({ "$ref": v }));
				} else {
					map.entry(k).or_insert(v);
				}
			}
		}
	}
	if !unmerged.is_empty() {
		map.insert("allOf".to_string(), Value::Array(unmerged));
	}

	if let Some(c) = map.remove("const") {
		map.insert("enum".to_string(), Value::Array(vec![c]));
	}

	for key in ["items", "additionalProperties"] {
		if let Some(v) = map.get_mut(key) {
			normalize_schema_node(v, defs, chain);
		}
	}
	if let Some(Value::Object(children)) = map.get_mut("properties") {
		for v in children.values_mut() {
			normalize_schema_node(v, defs, chain);
		}
	}
	for key in ["anyOf", "oneOf", "prefixItems"] {
		if let Some(Value::Array(children)) = map.get_mut(key) {
			for v in children.iter_mut() {
				normalize_schema_node(v, defs, chain);
			}
		}
	}
	chain.truncate(chain_len);
}
