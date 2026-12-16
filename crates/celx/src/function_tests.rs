use assert_matches::assert_matches;
use cel::types::dynamic::DynamicValue;
use cel::{Context, Program, Value, context};
use serde_json::json;

use crate::insert_all;

fn eval(expr: &str) -> anyhow::Result<Value<'static>> {
	eval_with_optimizations_check(expr, true)
}
fn eval_with_optimizations_check(expr: &str, check: bool) -> anyhow::Result<Value<'static>> {
	let prog = Program::compile(expr)?;
	let optimized = Program::compile_with_optimizer(expr, crate::DefaultOptimizer)?;
	let mut c = Context::default();
	insert_all(&mut c);

	let vars = Vars {
		foo: "hello",
		bar: "world",
	};
	let resolver = context::SingleVarResolver::new(
		&context::DefaultVariableResolver,
		"vars",
		Value::Dynamic(DynamicValue::new(&vars)),
	);

	let a = Value::resolve(prog.expression(), &c, &resolver)?.as_static();
	let b = Value::resolve(optimized.expression(), &c, &resolver)?.as_static();
	if check {
		assert_eq!(a, b, "optimizations changed behavior ({expr})");
	}

	Ok(a)
}
fn eval_non_static(expr: &str, f: impl FnOnce(Value<'_>)) -> anyhow::Result<()> {
	let expr = expr.to_string();
	let prog = Program::compile_with_optimizer(&expr, crate::DefaultOptimizer)?;
	let mut c = Context::default();
	insert_all(&mut c);

	let vars = Vars {
		foo: "hello",
		bar: "world",
	};
	let resolver = context::SingleVarResolver::new(
		&context::DefaultVariableResolver,
		"vars",
		Value::Dynamic(DynamicValue::new(&vars)),
	);

	let a = Value::resolve(prog.expression(), &c, &resolver)?;
	f(a);
	Ok(())
}

#[test]
fn with() {
	let expr = r#"[1,2].with(a, a + a)"#;
	assert(json!([1, 2, 1, 2]), expr);
	let expr = r#"cel.bind(a, [1,2], a + a)"#;
	assert(json!([1, 2, 1, 2]), expr);

	// with() should not materialize
	eval_non_static("vars.with(v, v)", |r| {
		assert_matches!(r, Value::Dynamic(_));
	})
	.unwrap();
}

#[test]
fn variables_includes_resolver_variables() {
	assert(
		json!({"vars": {"foo": "hello", "bar": "world"}}),
		"variables()",
	);
}

#[test]
fn json() {
	let expr = r#"json('{"hi":1}').hi"#;
	assert(json!(1), expr);
	let expr = r#"json('{"hi":1}').unknown"#;
	assert_fails(expr);
}

#[test]
fn json_field() {
	let expr = r#"jsonField('{"hi":1}', "hi")"#;
	assert(json!(1), expr);
	let expr = r#"jsonField('{"hi":1}', "unknown")"#;
	assert_fails(expr);
}

#[test]
fn unvalidated_jwt_payload() {
	let expr = r#"unvalidatedJwtPayload("eyJhbGciOiJub25lIn0.eyJzdWIiOiIxMjMiLCJhZG1pbiI6dHJ1ZX0.")"#;
	assert(json!({"sub": "123", "admin": true}), expr);
	// This payload contains a `-` in the encoded JWT segment, so it verifies we use
	// base64url decoding rather than standard base64.
	let expr = r#"unvalidatedJwtPayload("eyJhbGciOiJub25lIn0.eyJkYXRhIjoifn5-In0.").data"#;
	assert(json!("~~~"), expr);

	assert_fails(r#"unvalidatedJwtPayload("not-a-jwt")"#);
	assert_fails(r#"unvalidatedJwtPayload("a.b.c")"#);
}

#[test]
fn recurse() {
	let chain = r#"{"v": 1, "next": {"v": 2, "next": {"v": 3}}}"#;
	assert(json!([{"v": 1}]), r#"{"v": 1}.recurse("next")"#);
	assert(
		json!([
			{"v": 1, "next": {"v": 2, "next": {"v": 3}}},
			{"v": 2, "next": {"v": 3}},
			{"v": 3},
		]),
		&format!(r#"{chain}.recurse("next")"#),
	);
	assert(
		json!([1, 2, 3]),
		&format!(r#"{chain}.recurse("next").map(n, n.v)"#),
	);
	assert(
		json!(true),
		&format!(r#"{chain}.recurse("next").all(n, n.v < 4)"#),
	);
	assert(
		json!(false),
		&format!(r#"{chain}.recurse("next").all(n, n.v < 3)"#),
	);

	let deep = (1..40).fold(r#"{"v": 0}"#.to_string(), |inner, i| {
		format!(r#"{{"v": {i}, "next": {inner}}}"#)
	});
	assert(json!(40), &format!(r#"size({deep}.recurse("next"))"#));

	assert_fails(r#"{"v": 1, "next": "x"}.recurse("next")"#);
	assert_fails(r#"{"v": 1, "next": null}.recurse("next")"#);
	assert_fails(r#"{"v": 1, "next": [{"v": 2}]}.recurse("next")"#);
	assert_fails(r#""x".recurse("next")"#);
	assert_fails(r#"{"v": 1}.recurse(1)"#);
}

#[test]
fn recurse_dynamic() {
	let eval_data = |data: serde_json::Value, expr: &str| {
		let prog = Program::compile(expr).unwrap();
		let mut c = Context::default();
		insert_all(&mut c);
		let resolver = context::SingleVarResolver::new(
			&context::DefaultVariableResolver,
			"data",
			Value::Dynamic(DynamicValue::new(&data)),
		);
		Value::resolve(prog.expression(), &c, &resolver).map(|v| {
			if expr.ends_with(".recurse(\"next\")") {
				// Nodes are views over the input, not copies.
				let Value::List(l) = &v else { panic!("{v:?}") };
				assert!(l.as_ref().iter().all(|n| matches!(n, Value::Dynamic(_))));
			}
			v.json().unwrap()
		})
	};

	let chain = json!({"v": 1, "next": {"v": 2, "next": {"v": 3}}});
	assert_eq!(
		json!([{"v": 1, "next": {"v": 2, "next": {"v": 3}}}, {"v": 2, "next": {"v": 3}}, {"v": 3}]),
		eval_data(chain.clone(), r#"data.recurse("next")"#).unwrap()
	);
	assert_eq!(
		json!([{"v": 1}]),
		eval_data(json!({"v": 1}), r#"data.recurse("next")"#).unwrap()
	);
	assert_eq!(
		json!([1, 2, 3]),
		eval_data(chain.clone(), r#"data.recurse("next").map(n, n.v)"#).unwrap()
	);
	assert_eq!(
		json!([2, 3]),
		eval_data(chain, r#"data.next.recurse("next").map(n, n.v)"#).unwrap()
	);

	let deep = (1..200).fold(json!({"v": 0}), |inner, i| json!({"v": i, "next": inner}));
	assert_eq!(
		json!(200),
		eval_data(deep, r#"size(data.recurse("next"))"#).unwrap()
	);

	let err = eval_data(
		json!({"v": 1, "next": [{"v": 2}]}),
		r#"data.recurse("next")"#,
	)
	.unwrap_err();
	assert!(err.to_string().contains("got 'list'"), "{err}");
	for data in [
		json!({"v": 1, "next": "x"}),
		json!({"v": 1, "next": null}),
		json!("x"),
		json!([{"v": 1}]),
	] {
		assert!(
			eval_data(data.clone(), r#"data.recurse("next")"#).is_err(),
			"{data}"
		);
	}
}

#[test]
fn recurse_materializes_only_last_dynamic_node() {
	let chain = Node::chain(3);
	let prog = Program::compile(r#"data.recurse("next")"#).unwrap();
	let mut c = Context::default();
	insert_all(&mut c);
	let resolver = context::SingleVarResolver::new(
		&context::DefaultVariableResolver,
		"data",
		Value::Dynamic(DynamicValue::new(&chain)),
	);
	let Value::List(l) = Value::resolve(prog.expression(), &c, &resolver).unwrap() else {
		panic!("expected a list");
	};
	assert_eq!(3, l.as_ref().len());
	assert_eq!(vec![0, 0, 1], chain.materialize_counts());
}

/// A dynamic linked list that counts how often each node is materialized.
#[derive(Debug)]
struct Node {
	v: i64,
	next: Option<Box<Node>>,
	materialized: std::sync::atomic::AtomicUsize,
}

impl Node {
	fn chain(len: i64) -> Node {
		(0..len)
			.rev()
			.fold(None, |next, v| {
				Some(Node {
					v,
					next: next.map(Box::new),
					materialized: Default::default(),
				})
			})
			.unwrap()
	}

	fn materialize_counts(&self) -> Vec<usize> {
		let mut counts = Vec::new();
		let mut node = Some(self);
		while let Some(n) = node {
			counts.push(n.materialized.load(std::sync::atomic::Ordering::Relaxed));
			node = n.next.as_deref();
		}
		counts
	}
}

impl cel::types::dynamic::DynamicType for Node {
	fn materialize(&self) -> Value<'_> {
		self
			.materialized
			.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
		cel::to_value(json!({"v": self.v})).unwrap()
	}

	fn field(&self, field: &str) -> Option<Value<'_>> {
		match field {
			"v" => Some(Value::Int(self.v)),
			"next" => self
				.next
				.as_deref()
				.map(|n| Value::Dynamic(DynamicValue::new(n))),
			_ => None,
		}
	}
}

#[test]
fn random() {
	let expr = r#"int(random() * 10.0)"#;
	let v = eval_with_optimizations_check(expr, false)
		.unwrap()
		.json()
		.unwrap()
		.as_i64()
		.unwrap();
	assert!((0..=10).contains(&v));
}

#[test]
fn base64() {
	let expr = r#"base64.encode('hello')"#;
	assert(json!("aGVsbG8="), expr);
	// Test old format
	let expr = r#"base64Encode('hello')"#;
	assert(json!("aGVsbG8="), expr);

	let expr = r#"string(base64.decode("aGVsbG8="))"#;
	assert(json!("hello"), expr);

	let expr = r#"string(base64.decode(base64.encode("hello")))"#;
	assert(json!("hello"), expr);
	// Test old format as well
	let expr = r#"string(base64Decode(base64Encode("hello")))"#;
	assert(json!("hello"), expr);

	// Unadded
	let expr = r#"string(base64.decode('Zg=='))"#;
	assert(json!("f"), expr);
	// Padded
	let expr = r#"string(base64.decode('Zg'))"#;
	assert(json!("f"), expr);
}

#[test]
fn url() {
	assert(
		json!("hello%20world%2F%3Fx%3D1%26y%3D2"),
		r#"url.encode("hello world/?x=1&y=2")"#,
	);
	assert(json!("abc-._~"), r#"url.encode("abc-._~")"#);
	assert(json!("%21"), r#"url.encode("!")"#);
	assert(
		json!("hello world/?x=1&y=2"),
		r#"url.decode("hello%20world%2F%3Fx%3D1%26y%3D2")"#,
	);
	assert(json!("a+b"), r#"url.decode("a+b")"#);
	assert(
		json!("hello world"),
		r#"url.decode(url.encode("hello world"))"#,
	);

	assert(json!("hello"), r#"url.encode("hello")"#);
	assert_fails(r#"url.decode("%FF")"#);
}

#[test]
fn form() {
	assert(
		json!({"client_id": "abc", "scope": "openid profile"}),
		r#"form.decode("client_id=abc&scope=openid+profile")"#,
	);
	assert(json!({"a": ["1", "2"]}), r#"form.decode("a=1&a=2")"#);
	assert(
		json!({"a": ["1", "2", "3"], "b": "x"}),
		r#"form.decode("a=1&b=x&a=2&a=3")"#,
	);
	assert(
		json!("scope=openid+profile"),
		r#"form.encode({"scope": "openid profile"})"#,
	);
	assert(
		json!({"client_id": "app id", "scope": "openid profile"}),
		r#"form.decode(form.encode({"client_id": "app id", "scope": "openid profile"}))"#,
	);
	assert(
		json!({
			"client_id": "app-id",
			"scope": "openid profile api://app-id/access_as_user",
		}),
		r#"form.decode(form.encode(form.decode("").merge({"client_id": "app-id", "scope": "openid profile api://app-id/access_as_user"})))"#,
	);
	assert(
		json!({
			"client_id": "app-id",
			"device_code": "abc",
			"grant_type": "urn:ietf:params:oauth:grant-type:device_code",
		}),
		r#"form.decode(form.encode(form.decode("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code&device_code=abc").merge({"client_id": "app-id"})))"#,
	);

	assert_fails(r#"form.decode({})"#);
	assert_fails(r#"form.encode([])"#);
	assert_fails(r#"form.encode({"bad": {}})"#);
}

#[test]
fn hashes() {
	assert(
		json!("aaf4c61ddcc5e8a2dabede0f3b482cd9aea9434d"),
		r#"sha1.encode("hello")"#,
	);
	assert(
		json!("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"),
		r#"sha256.encode("hello")"#,
	);
	assert(
		json!("5d41402abc4b2a76b9719d911017c592"),
		r#"md5.encode("hello")"#,
	);
}

#[test]
fn math() {
	assert(json!(1), "math.least(1)");
	assert(json!(2), "math.greatest(1, 2)");
	assert(json!(-100.0), "math.least([-42.0, -21.5, -100.0])");
	assert(json!(-21.5), "math.greatest(-42.0, -21.5, -100.0)");
	assert(json!(true), "math.least(1, -2.0) == -2.0");
	assert(json!(true), "math.least(2, 1u) == 1u");
	assert(json!(true), "math.least(1.5, -2) == -2");
	assert(json!(true), "math.least(1u, -2) == -2");
	assert(json!(true), "math.greatest(1, -2.0) == 1");
	assert(json!(true), "math.greatest(1.5, 2) == 2");
	assert(json!(true), "math.greatest(1u, -2) == 1u");
	assert(json!(true), "math.greatest(2u, 2.5) == 2.5");
	assert(json!(true), "math.greatest([1u, 0.0, 0u]) == 1");
	assert_fails("math.least()");
	assert_fails("math.greatest([])");
	assert_fails(r#"math.least("string")"#);

	assert(json!(2.0), "math.ceil(1.2)");
	assert(json!(-2.0), "math.floor(-1.2)");
	assert(json!(2.0), "math.round(1.5)");
	assert(json!(-2.0), "math.round(-1.5)");
	assert(json!(true), "math.isNaN(math.round(0.0 / 0.0))");
	assert(json!(-1.0), "math.trunc(-1.3)");

	assert(json!(1), "math.abs(-1)");
	assert(json!(1u64), "math.abs(1u)");
	assert(json!(1.5), "math.abs(-1.5)");
	assert_fails("math.abs(-9223372036854775808)");
	assert(json!(-1), "math.sign(-42)");
	assert(json!(0), "math.sign(0)");
	assert(json!(1), "math.sign(42)");
	assert(json!(1u64), "math.sign(42u)");
	assert(json!(-1.0), "math.sign(-0.3)");
	assert(json!(0.0), "math.sign(0.0)");
	assert(json!(1.0), "math.sign(1.0 / 0.0)");
	assert(json!(-1.0), "math.sign(-1.0 / 0.0)");
	assert(json!(true), "math.isNaN(math.sign(0.0 / 0.0))");

	assert(json!(true), "math.isInf(1.0 / 0.0)");
	assert(json!(true), "math.isNaN(0.0 / 0.0)");
	assert(json!(false), "math.isFinite(0.0 / 0.0)");
	assert(json!(true), "math.isFinite(1.2)");
	assert(json!(9.0), "math.sqrt(81)");
	assert(json!(9.055385138137417), "math.sqrt(82)");
	assert(json!(true), "math.isNaN(math.sqrt(-15.34))");

	assert(json!(3u64), "math.bitOr(1u, 2u)");
	assert(json!(-2), "math.bitOr(-2, -4)");
	assert(json!(2u64), "math.bitAnd(3u, 2u)");
	assert(json!(-7), "math.bitAnd(-3, -5)");
	assert(json!(6u64), "math.bitXor(3u, 5u)");
	assert(json!(2), "math.bitXor(1, 3)");
	assert(
		json!("AQ=="),
		r#"base64.encode(math.bitAnd(base64.decode("BQ=="), base64.decode("Aw==")))"#,
	);
	assert(
		json!("Bw=="),
		r#"base64.encode(math.bitOr(base64.decode("BQ=="), base64.decode("Aw==")))"#,
	);
	assert(
		json!("Bg=="),
		r#"base64.encode(math.bitXor(base64.decode("BQ=="), base64.decode("Aw==")))"#,
	);
	assert(
		json!("AAE="),
		r#"base64.encode(math.bitAnd(base64.decode("AAE="), base64.decode("AQ==")))"#,
	);
	assert(json!(4), r#"math.bitAnd(0x4, base64.decode("BQ=="))"#);
	assert(json!(0), r#"math.bitAnd(0x2, base64.decode("BQ=="))"#);
	assert(json!(4), r#"math.bitAnd(base64.decode("BQ=="), 0x4)"#);
	assert(json!(4u64), r#"math.bitAnd(0x4u, base64.decode("BQ=="))"#);
	assert(json!(4), r#"math.bitAnd(0x4, base64.decode("AQAF"))"#);
	assert(
		json!(true),
		r#"base64.decode("BQ==").with(user, {
			"read": 0x4,
			"rwx": 0x5,
			"rw": 0x7,
		}.with(tools, tools.filter(x, math.bitAnd(tools[x], user) == tools[x]).with(allowed,
			allowed.size() == 2 && allowed.contains("read") && allowed.contains("rwx")
		)))"#,
	);
	assert(json!(-2), "math.bitNot(1)");
	assert(json!(u64::MAX), "math.bitNot(0u)");
	assert(json!(4), "math.bitShiftLeft(1, 2)");
	assert(json!(-4), "math.bitShiftLeft(-1, 2)");
	assert(json!(0u64), "math.bitShiftLeft(1u, 200)");
	assert(json!(256), "math.bitShiftRight(1024, 2)");
	assert(json!(0u64), "math.bitShiftRight(1024u, 64)");
	assert(
		json!(2305843009213693824i64),
		"math.bitShiftRight(-1024, 3)",
	);
	assert(json!(0), "math.bitShiftRight(-1024, 64)");
	assert_fails("math.bitShiftLeft(1, -1)");
	assert_fails("math.bitAnd(1, 2u)");
	assert_fails(&format!(
		r#"math.bitAnd(base64.decode("{}"), b"\x01")"#,
		base64::Engine::encode(&base64::prelude::BASE64_STANDARD, vec![0u8; 33])
	));
	assert_fails(r#"math.bitAnd(-1, base64.decode("BQ=="))"#);
}

#[test]
fn map_values() {
	let expr = r#"{"a": 1, "b": 2}.mapValues(v, v * 2)"#;
	assert(json!({"a": 2, "b": 4}), expr);
	let expr = r#"vars.mapValues(v, v +  ' hi')"#;
	assert(json!({"bar": "world hi", "foo": "hello hi"}), expr);
}

#[test]
fn filter_keys() {
	// Basic: keep only key "a"
	assert(
		json!({"a": 1}),
		r#"{"a": 1, "b": 2}.filterKeys(k, k == "a")"#,
	);
	// Prefix allowlist (primary use case)
	assert(
		json!({"model": "gpt", "messages": []}),
		r#"{"model": "gpt", "messages": [], "secret": "x"}.filterKeys(k, k == "model" || k == "messages")"#,
	);
	// Prefix removal via inverted predicate (replaces removeKeys)
	assert(
		json!({"model": "y"}),
		r#"{"anthropic_ver": "x", "model": "y"}.filterKeys(k, !k.startsWith("anthropic_"))"#,
	);
	// No keys match — empty result
	assert(json!({}), r#"{"a": 1}.filterKeys(k, k == "z")"#);
	// All keys match — all kept
	assert(
		json!({"a": 1, "b": 2}),
		r#"{"a": 1, "b": 2}.filterKeys(k, true)"#,
	);
	// None match (false) — empty result
	assert(json!({}), r#"{"a": 1, "b": 2}.filterKeys(k, false)"#);
	// Nested values preserved
	assert(
		json!({"a": {"x": 1}}),
		r#"{"a": {"x": 1}, "b": 2}.filterKeys(k, k != "b")"#,
	);
	// Chaining filterKeys with itself
	assert(
		json!({"a": 1}),
		r#"{"a": 1, "b": 2, "c": 3}.filterKeys(k, k != "c").filterKeys(k, k == "a")"#,
	);
	// Chaining with mapValues
	assert(
		json!({"a": 2}),
		r#"{"a": 1, "secret": 99}.filterKeys(k, k != "secret").mapValues(v, v * 2)"#,
	);
	// Empty map input
	assert(json!({}), r#"{}.filterKeys(k, true)"#);
	// Predicate that errors propagates failure
	assert_fails(r#"{"a": 1}.filterKeys(k, k / 0)"#);
	// Dynamic variable receiver
	assert(json!({"bar": "world"}), r#"vars.filterKeys(k, k != "foo")"#);
	// Non-bool predicate fails
	assert_fails(r#"{"a": 1}.filterKeys(k, 42)"#);
	// Non-map receiver fails
	assert_fails(r#"[1, 2].filterKeys(k, true)"#);
}

#[test]
fn default() {
	let expr = r#"default(a, "b")"#;
	assert(json!("b"), expr);
	let expr = r#"default({"a":1}["a"], 2)"#;
	assert(json!(1), expr);
	let expr = r#"default({"a":1}["b"], 2)"#;
	assert(json!(2), expr);
	let expr = r#"default(a.b, "b")"#;
	assert(json!("b"), expr);

	// default() should not materialize
	eval_non_static("default(a.b, vars)", |r| {
		assert_matches!(r, Value::Dynamic(_));
	})
	.unwrap();
}

#[test]
fn coalesce() {
	let expr = r#"coalesce(a, "b")"#;
	assert(json!("b"), expr);
	let expr = r#"coalesce({"a":1}["b"], {"a":2}["a"], 3)"#;
	assert(json!(2), expr);
	let expr = r#"coalesce(fail("bad"), 1 / 0, "fallback")"#;
	assert(json!("fallback"), expr);
	let expr = r#"coalesce(null, "fallback")"#;
	assert(json!("fallback"), expr);
	let expr = r#"coalesce(null)"#;
	assert(json!(null), expr);
	assert_fails(r#"coalesce(fail("bad"), 1 / 0)"#);
	assert_fails(r#"coalesce()"#);

	// coalesce() should not materialize the selected value
	eval_non_static("coalesce(fail('bad'), vars)", |r| {
		assert_matches!(r, Value::Dynamic(_));
	})
	.unwrap();
}

#[test]
fn regex_replace() {
	let expr = r#""/path/1/id/499c81c2/bar".regexReplace("/path/([0-9]+?)/id/([0-9a-z]{8})/bar", "/path/{n}/id/{id}/bar")"#;
	assert(json!("/path/{n}/id/{id}/bar"), expr);
	let expr = r#""blah id=1234 bar".regexReplace("id=(.+?) ", "[$1] ")"#;
	assert(json!("blah [1234] bar"), expr);
	let expr = r#""/id/1234/data".regexReplace("/id/[0-9]*/", "/id/{id}/")"#;
	assert(json!("/id/{id}/data"), expr);
	let expr = r#""ab".regexReplace("a" + "b", "12")"#;
	assert(json!("12"), expr);
}

#[test]
fn regex_replace_all() {
	assert(
		json!("[EMAIL], [EMAIL]"),
		r#""alice@example.com, bob@example.org".regexReplaceAll("[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+[.][A-Za-z]{2,}", "[EMAIL]")"#,
	);
	assert(
		json!("[123] [456]"),
		r#""id=123 id=456".regexReplaceAll("id=([0-9]+)", "[$1]")"#,
	);
	assert(
		json!("unchanged"),
		r#""unchanged".regexReplaceAll("[0-9]+", "x")"#,
	);
	assert!(eval(r#""text".regexReplaceAll("[", "x")"#).is_err());
	// The existing function continues to replace only the first match.
	assert(json!("x 456"), r#""123 456".regexReplace("[0-9]+", "x")"#);
}

#[test]
fn merge_maps() {
	let expr = r#"{"a":2}.merge({"b":3})"#;
	assert(json!({"a":2, "b":3}), expr);
	let expr = r#"{"a":2}.merge({"a":3})"#;
	assert(json!({"a":3}), expr);
}

#[test]
fn lists() {
	assert(json!([2, 3]), "[1, 2, 3, 4].slice(1, 3)");
	assert(json!([]), "[1, 2, 3, 4].slice(4, 4)");
	assert_fails("[1, 2, 3, 4].slice(1, 5)");
	assert(json!([1, 2]), "[1, 2, 1, 2].distinct()");
	assert(json!([3, 2, 1]), "[1, 2, 3].reverse()");
	assert(json!(["a", "b", "c"]), "['c', 'a', 'b'].sort()");
	assert_fails("[1, 1u].sort()");
	assert(
		json!(["b", "a", "c"]),
		"[{'n': 'a', 'k': 2}, {'n': 'b', 'k': 1}, {'n': 'c', 'k': 2}].sortBy(e, e.k).map(e, e.n)",
	);
}

#[test]
fn json_merge_preserves_key_order() {
	let body = r#"{
		"model": "random",
		"max_tokens": 10240000,
		"messages": [{"role": "user", "content": "What is the weather like in San Francisco?"}],
		"tools": [{"type": "function", "function": {
			"name": "get_weather",
			"description": "Get the current weather in a given location",
			"parameters": {
				"type": "object",
				"properties": {
					"location": {"type": "string", "description": "The city and state, e.g. San Francisco, CA"},
					"unit": {"type": "string", "enum": ["celsius", "fahrenheit"], "description": "The unit of temperature"}
				},
				"required": ["location"]
			}
		}}]
	}"#;
	let expr = r#"json(request.body).with(b,
		toJson(b.merge({"max_tokens": has(b.max_tokens) ? min(b.max_tokens, 128000) : 128000})))"#;
	let mut ctx = Context::default();
	insert_all(&mut ctx);
	for has_max_tokens in [true, false] {
		let mut body: serde_json::Value = serde_json::from_str(body).unwrap();
		if !has_max_tokens {
			body.as_object_mut().unwrap().shift_remove("max_tokens");
		}
		let request = cel::to_value(json!({"body": body.to_string()})).unwrap();
		body["max_tokens"] = json!(128000);
		let expected = body.to_string();
		for program in [
			Program::compile(expr).unwrap(),
			Program::compile_with_optimizer(expr, crate::DefaultOptimizer).unwrap(),
		] {
			let resolver = context::SingleVarResolver::new(
				&context::DefaultVariableResolver,
				"request",
				request.clone(),
			);
			for _ in 0..16 {
				let result = Value::resolve(program.expression(), &ctx, &resolver).unwrap();
				// Compare serialized strings: JSON object equality ignores key order.
				assert_eq!(result, Value::from(expected.clone()));
			}
		}
	}
}

#[test]
fn ip() {
	let expr = r#"ip('192.168.0.1')"#;
	assert(json!("192.168.0.1"), expr);
	let expr = r#"ip('192.168.0.1.0')"#;
	assert_fails(expr);

	let expr = r#"ip("192.168.0.1").family()"#;
	assert(json!(4), expr);

	let expr = r#"isIP('192.168.0.1')"#;
	assert(json!(true), expr);
	let expr = r#"isIP('192.168.0.1.0')"#;
	assert(json!(false), expr);

	let expr = r#"ip.isCanonical("127.0.0.1")"#;
	assert(json!(true), expr);

	let expr = r#"ip.isCanonical("127.0.0.1.0")"#;
	assert_fails(expr);

	let expr = r#"ip("192.168.0.1").family()"#;
	assert(json!(4), expr);

	let expr = r#"ip("0.0.0.0").isUnspecified()"#;
	assert(json!(true), expr);
	let expr = r#"ip("127.0.0.1").isUnspecified()"#;
	assert(json!(false), expr);

	let expr = r#"ip("127.0.0.1").isLoopback()"#;
	assert(json!(true), expr);
	let expr = r#"ip("1.2.3.4").isLoopback()"#;
	assert(json!(false), expr);

	let expr = r#"ip("224.0.0.1").isLinkLocalMulticast()"#;
	assert(json!(true), expr);
	let expr = r#"ip("224.0.1.1").isLinkLocalMulticast()"#;
	assert(json!(false), expr);

	let expr = r#"ip("169.254.169.254").isLinkLocalUnicast()"#;
	assert(json!(true), expr);

	let expr = r#"ip("192.168.0.1").isLinkLocalUnicast()"#;
	assert(json!(false), expr);

	let expr = r#"ip("192.168.0.1").isGlobalUnicast()"#;
	assert(json!(true), expr);

	let expr = r#"ip("255.255.255.255").isGlobalUnicast()"#;
	assert(json!(false), expr);

	// IPv6 tests
	let expr = r#"ip("2001:db8::68")"#;
	assert(json!("2001:db8::68"), expr);

	let expr = r#"ip("2001:db8:::68")"#;
	assert_fails(expr);

	let expr = r#"isIP("2001:db8::68")"#;
	assert(json!(true), expr);

	let expr = r#"isIP("2001:db8:::68")"#;
	assert(json!(false), expr);

	let expr = r#"ip.isCanonical("2001:db8::68")"#;
	assert(json!(true), expr);

	let expr = r#"ip.isCanonical("2001:DB8::68")"#;
	assert(json!(false), expr);

	let expr = r#"ip.isCanonical("2001:db8:::68")"#;
	assert_fails(expr);

	let expr = r#"ip("2001:db8::68").family()"#;
	assert(json!(6), expr);

	let expr = r#"ip("::").isUnspecified()"#;
	assert(json!(true), expr);

	let expr = r#"ip("::1").isUnspecified()"#;
	assert(json!(false), expr);

	let expr = r#"ip("::1").isLoopback()"#;
	assert(json!(true), expr);

	let expr = r#"ip("2001:db8::abcd").isLoopback()"#;
	assert(json!(false), expr);

	let expr = r#"ip("ff02::1").isLinkLocalMulticast()"#;
	assert(json!(true), expr);

	let expr = r#"ip("fd00::1").isLinkLocalMulticast()"#;
	assert(json!(false), expr);

	let expr = r#"ip("fe80::1").isLinkLocalUnicast()"#;
	assert(json!(true), expr);

	let expr = r#"ip("fd80::1").isLinkLocalUnicast()"#;
	assert(json!(false), expr);

	let expr = r#"ip("2001:db8::abcd").isGlobalUnicast()"#;
	assert(json!(true), expr);

	let expr = r#"ip("ff00::1").isGlobalUnicast()"#;
	assert(json!(false), expr);

	let expr = r#"ip("fd00::1").isGlobalUnicast()"#;
	assert(json!(true), expr);

	let expr = r#"string(ip("192.168.0.1"))"#;
	assert(json!("192.168.0.1"), expr);
	let expr = r#"string(cidr("192.168.0.0/24"))"#;
	assert(json!("192.168.0.0/24"), expr);

	let expr = r#"isIP(cidr("192.168.0.0/24"))"#;
	assert_fails(expr);
}

#[test]
fn cidr() {
	let expr = r#"cidr('127.0.0.1/8')"#;
	assert(json!("127.0.0.1/8"), expr);

	let expr = r#"isCIDR('127.0.0.1/8')"#;
	assert(json!(true), expr);
	let expr = r#"isCIDR('127.0.0.1')"#;
	assert(json!(false), expr);

	let expr = r#"cidr('127.0.0.1/8').containsIP(ip('127.0.0.1'))"#;
	assert(json!(true), expr);
	let expr = r#"cidr('127.0.0.1/8').containsIP(ip('128.0.0.1'))"#;
	assert(json!(false), expr);

	let expr = r#"cidr('127.0.0.1/8').containsCIDR(cidr('128.0.0.1/32'))"#;
	assert(json!(false), expr);
	let expr = r#"cidr('127.0.0.1/8').containsCIDR(cidr('127.0.0.1/27'))"#;
	assert(json!(true), expr);
	let expr = r#"cidr('127.0.0.1/8').containsCIDR(cidr('127.0.0.1/32'))"#;
	assert(json!(true), expr);

	let expr = r#"cidr('127.0.0.0/8').masked()"#;
	assert(json!("127.0.0.0/8"), expr);
	let expr = r#"cidr('127.0.7.1/8').masked()"#;
	assert(json!("127.0.0.0/8"), expr);

	let expr = r#"cidr('127.0.7.1/8').prefixLength()"#;
	assert(json!(8), expr);
	let expr = r#"cidr('::1/128').prefixLength()"#;
	assert(json!(128), expr);

	let expr = r#"cidr('127.0.0.1/8').containsIP('127.0.0.1')"#;
	assert(json!(true), expr);
	let expr = r#"cidr('127.0.0.1/8').containsCIDR('127.0.0.1/27')"#;
	assert(json!(true), expr);
}

#[test]
fn uuid() {
	// Test that uuid() returns a string
	let expr = r#"uuid()"#;
	let result = eval_with_optimizations_check(expr, false)
		.unwrap()
		.json()
		.unwrap();
	assert!(result.is_string(), "uuid() should return a string");
	// Test that it's formatted like a UUID (8-4-4-4-12 hex digits)
	let uuid_str = result.as_str().unwrap();
	assert_eq!(uuid_str.len(), 36, "UUID should be 36 characters long");
	assert_eq!(uuid_str.chars().nth(8).unwrap(), '-');
	assert_eq!(uuid_str.chars().nth(13).unwrap(), '-');
	assert_eq!(uuid_str.chars().nth(18).unwrap(), '-');
	assert_eq!(uuid_str.chars().nth(23).unwrap(), '-');
	// Test that it conforms to UUID version 4 format specifications
	// The version field (at index 14, the 15th character) should be '4'
	assert_eq!(
		uuid_str.chars().nth(14).unwrap(),
		'4',
		"UUID version field should be '4'"
	);
	// The variant field (at index 19, i.e., the 20th character) should be one of '8', '9', 'a', or 'b'
	let variant_char = uuid_str.chars().nth(19).unwrap();
	assert!(
		['8', '9', 'a', 'b'].contains(&variant_char),
		"UUID variant field should be '8', '9', 'a', or 'b', got '{}'",
		variant_char
	);
	// Test that multiple calls return different UUIDs
	let result2 = eval_with_optimizations_check(expr, false)
		.unwrap()
		.json()
		.unwrap();
	assert_ne!(
		result, result2,
		"Multiple uuid() calls should return different values"
	);
}
fn assert(want: serde_json::Value, expr: &str) {
	assert_eq!(
		want,
		eval(expr)
			.unwrap_or_else(|e| panic!("{expr}: {e}"))
			.json()
			.unwrap(),
		"expression: {expr}"
	);
}

fn assert_fails(expr: &str) {
	assert!(eval(expr).is_err(), "expression: {expr}");
}

#[derive(Debug, Clone, cel::DynamicType)]
struct Vars<'a> {
	foo: &'a str,
	bar: &'a str,
}
