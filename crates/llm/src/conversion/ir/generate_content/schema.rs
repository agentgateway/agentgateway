use std::collections::HashSet;

use indexmap::IndexSet;
use serde_json::{Map, Value, json};

/// How much inlining `$defs` targets may grow one request's tool schemas, as counted by `measure`.
pub const INLINE_BUDGET: usize = 1 << 20;

/// The deepest a normalized schema may nest. Requests parsed from JSON nest at most 128 deep, and
/// the result is later serialized and dropped recursively.
pub const MAX_DEPTH: usize = 256;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Limit {
	#[error("grow past the gemini schema size limit once allOf is flattened")]
	Size,
	#[error("nest past the gemini schema depth limit once allOf is flattened")]
	Depth,
}

/// Rewrite the JSON Schema keywords that `parametersJsonSchema` accepts but does not enforce:
/// `allOf` is flattened into its parent and `const` becomes a single-value `enum`. Each inlined
/// `$defs` target is charged to `budget` before it is copied.
pub fn normalize(mut schema: Value, budget: &mut usize) -> Result<Value, Limit> {
	let mut defs = Map::new();
	for key in ["$defs", "definitions"] {
		if let Some(Value::Object(d)) = schema.get(key) {
			defs.extend(d.clone());
		}
	}
	let mut normalizer = Normalizer {
		defs: &defs,
		chain: IndexSet::new(),
		budget,
	};
	normalizer.node(&mut schema, 1)?;
	for key in ["$defs", "definitions"] {
		if let Some(Value::Object(children)) = schema.get_mut(key) {
			for (name, v) in children.iter_mut() {
				normalizer.chain.insert(name.clone());
				// Below the root and its `$defs` object.
				normalizer.node(v, 3)?;
				normalizer.chain.clear();
			}
		}
	}
	Ok(schema)
}

struct Normalizer<'a> {
	defs: &'a Map<String, Value>,
	/// The `$defs` names inlined on the path from the root to the current node.
	chain: IndexSet<String>,
	budget: &'a mut usize,
}

impl Normalizer<'_> {
	/// `depth` counts `node` and its ancestors in the output document.
	fn node(&mut self, node: &mut Value, depth: usize) -> Result<(), Limit> {
		if depth > MAX_DEPTH {
			return Err(Limit::Depth);
		}
		let Value::Object(map) = node else {
			return Ok(());
		};
		let chain_len = self.chain.len();
		if map.contains_key("allOf") {
			self.flatten(map, depth)?;
		}
		if let Some(c) = map.remove("const") {
			let value_depth = match &c {
				Value::Array(_) | Value::Object(_) => measure(&c).1,
				_ => 1,
			};
			// The `enum` array adds a level above the value.
			if depth + 1 + value_depth > MAX_DEPTH {
				return Err(Limit::Depth);
			}
			map.insert("enum".to_string(), Value::Array(vec![c]));
		}
		for (key, child) in map.iter_mut() {
			match (key.as_str(), child) {
				("items" | "additionalProperties", v) => self.node(v, depth + 1)?,
				("properties", Value::Object(children)) => {
					for v in children.values_mut() {
						self.node(v, depth + 2)?;
					}
				},
				("anyOf" | "oneOf" | "prefixItems", Value::Array(children)) => {
					for v in children {
						self.node(v, depth + 2)?;
					}
				},
				_ => {},
			}
		}
		self.chain.truncate(chain_len);
		Ok(())
	}

	/// Merge `map`'s `allOf` members into it. `properties` is unioned by name and `required` is
	/// unioned; every other key is first-wins, with the parent's own keys ahead of any member's. A
	/// `$ref` that collides with the parent's stays in `allOf`. Members' own `allOf`s are appended
	/// to the parent's, so loop until none is left.
	fn flatten(&mut self, map: &mut Map<String, Value>, depth: usize) -> Result<(), Limit> {
		let chain_len = self.chain.len();
		let parent_required = map
			.get("required")
			.and_then(Value::as_array)
			.map_or(0, Vec::len);
		let mut unmerged = Vec::new();
		while let Some(Value::Array(members)) = map.remove("allOf") {
			// A lone member keeps its `$ref` unless the parent has one. Otherwise members can only be
			// merged by inlining their targets.
			let inline_refs = members.len() > 1 || map.contains_key("$ref");
			for mut m in members {
				if inline_refs {
					self.inline_refs(&mut m, chain_len, depth)?;
				}
				let Value::Object(mm) = m else { continue };
				merge_member(map, mm, &mut unmerged);
			}
		}
		if !unmerged.is_empty() {
			map.insert("allOf".to_string(), Value::Array(unmerged));
		}
		if let Some(Value::Array(required)) = map.get_mut("required")
			&& required.len() > parent_required
		{
			drop_merged_duplicates(required, parent_required);
		}
		Ok(())
	}

	/// Replace `member`'s local `$ref` with its target's keys until it has none left to follow. A
	/// target already inlined into this node (past `chain_len`) is dropped; one inlined further up
	/// the chain is recursive and stays a `$ref`. The member's keys are merged into a node at
	/// `depth`.
	fn inline_refs(
		&mut self,
		member: &mut Value,
		chain_len: usize,
		depth: usize,
	) -> Result<(), Limit> {
		while let Some(name) = local_ref(member)
			&& let Value::Object(mm) = member
		{
			match self.chain.get_index_of(&name) {
				Some(i) if i >= chain_len => {
					mm.remove("$ref");
					return Ok(());
				},
				Some(_) => return Ok(()),
				None => {},
			}
			let Some(target_value @ Value::Object(target)) = self.defs.get(&name) else {
				return Ok(());
			};
			let (size, target_depth) = measure(target_value);
			if depth + target_depth - 1 > MAX_DEPTH {
				return Err(Limit::Depth);
			}
			*self.budget = self.budget.checked_sub(size).ok_or(Limit::Size)?;
			mm.remove("$ref");
			for (k, v) in target {
				mm.entry(k.clone()).or_insert_with(|| v.clone());
			}
			self.chain.insert(name);
		}
		Ok(())
	}
}

/// Returns the size and depth of `value`. Size counts one per JSON value plus the length of every
/// string and object key, close to its serialized length.
fn measure(value: &Value) -> (usize, usize) {
	let (mut size, mut depth) = (0, 0);
	let mut stack = vec![(value, 1)];
	while let Some((v, d)) = stack.pop() {
		size += 1;
		depth = depth.max(d);
		match v {
			Value::String(s) => size += s.len(),
			Value::Array(items) => stack.extend(items.iter().map(|c| (c, d + 1))),
			Value::Object(map) => {
				for (k, c) in map {
					size += k.len();
					stack.push((c, d + 1));
				}
			},
			Value::Null | Value::Bool(_) | Value::Number(_) => {},
		}
	}
	(size, depth)
}

fn local_ref(member: &Value) -> Option<String> {
	let r = member.get("$ref")?.as_str()?;
	r.strip_prefix("#/$defs/")
		.or_else(|| r.strip_prefix("#/definitions/"))
		.map(str::to_string)
}

fn merge_member(
	map: &mut Map<String, Value>,
	member: Map<String, Value>,
	unmerged: &mut Vec<Value>,
) {
	for (k, v) in member {
		if k == "properties"
			&& let Value::Object(src) = v
		{
			if let Value::Object(dst) = map.entry(k).or_insert_with(|| json!({})) {
				for (pk, pv) in src {
					dst.entry(pk).or_insert(pv);
				}
			}
		} else if (k == "required" || k == "allOf")
			&& let Value::Array(src) = v
		{
			if let Value::Array(dst) = map.entry(k).or_insert_with(|| json!([])) {
				dst.extend(src);
			}
		} else if k == "$ref" && map.get("$ref").is_some_and(|r| r != &v) {
			unmerged.push(json!({ "$ref": v }));
		} else {
			map.entry(k).or_insert(v);
		}
	}
}

/// Drop each merged item that repeats an earlier one. The first `parent_len` items are the parent's
/// own and are kept as they are.
fn drop_merged_duplicates(items: &mut Vec<Value>, parent_len: usize) {
	let mut seen = HashSet::with_capacity(items.len());
	let keep: Vec<bool> = items
		.iter()
		.enumerate()
		.map(|(i, item)| seen.insert(item) || i < parent_len)
		.collect();
	let mut keep = keep.into_iter();
	items.retain(|_| keep.next().expect("one flag per item"));
}

/// Rewrite a schema in Gemini's OpenAPI dialect (`parameters`, `responseSchema`) as JSON Schema:
/// type names are lowercase, `nullable` adds `null` to the type and `propertyOrdering` is
/// Gemini's own.
pub fn to_json_schema(schema: &Value) -> Value {
	let Value::Object(fields) = schema else {
		return schema.clone();
	};
	let mut out = serde_json::Map::new();
	let nullable = fields.get("nullable") == Some(&Value::Bool(true));
	for (key, value) in fields {
		let value = match key.as_str() {
			"nullable" | "propertyOrdering" => continue,
			"type" => match value {
				Value::String(name) if nullable => json!([name.to_ascii_lowercase(), "null"]),
				Value::String(name) => Value::String(name.to_ascii_lowercase()),
				other => other.clone(),
			},
			"properties" | "$defs" | "definitions" => match value {
				Value::Object(children) => Value::Object(
					children
						.iter()
						.map(|(name, child)| (name.clone(), to_json_schema(child)))
						.collect(),
				),
				other => other.clone(),
			},
			"items" | "additionalProperties" | "not" => to_json_schema(value),
			"anyOf" | "oneOf" | "allOf" | "prefixItems" => match value {
				Value::Array(members) => Value::Array(members.iter().map(to_json_schema).collect()),
				other => other.clone(),
			},
			_ => value.clone(),
		};
		out.insert(key.clone(), value);
	}
	Value::Object(out)
}
