use cel::common::ast::{CallExpr, Expr, SelectExpr};
use cel::context::DefaultVariableResolver;
use cel::objects::{OpaqueValue, StringValue};
use cel::{Context, ExecutionError, FunctionContext, IdedExpr, ResolveResult, Value};
use serde::Serialize;

pub fn insert_all(ctx: &mut Context) {
	ctx.add_function("precompiled_matches", PrecompileRegex::precompiled_matches);
	ctx.add_function("precompiled_replace", PrecompileRegex::precompiled_replace);
	ctx.add_function(
		"precompiled_replace_all",
		PrecompileRegex::precompiled_replace_all,
	);
}

pub struct DefaultOptimizer;
impl DefaultOptimizer {
	fn specialize_member(&self, c: &SelectExpr) -> Option<Expr> {
		let SelectExpr {
			operand,
			field,
			test,
		} = c;
		if *test {
			return None;
		}
		match &operand.expr {
			// json(data).field -> jsonField(data, "field")
			Expr::Call(c) if c.func_name == "json" && c.target.is_none() && c.args.len() == 1 => {
				Some(Expr::Call(CallExpr {
					func_name: "jsonField".to_string(),
					target: None,
					args: vec![
						c.args[0].clone(),
						IdedExpr {
							id: operand.id,
							expr: Expr::Inline(Value::String(StringValue::Owned(field.clone()))),
						},
					],
				}))
			},
			_ => None,
		}
	}
	fn specialize_call(&self, c: &CallExpr) -> Option<Expr> {
		match c.func_name.as_str() {
			"cidr" if c.args.len() == 1 && c.target.is_none() => {
				let arg = c.args.first()?.clone();
				let Value::String(arg) = expr_as_value(arg)? else {
					return None;
				};
				let parsed = super::cidr::Cidr::new(&arg)?;
				Some(Expr::Inline(Value::Object(OpaqueValue::new(parsed))))
			},
			"ip" if c.args.len() == 1 && c.target.is_none() => {
				let arg = c.args.first()?.clone();
				let Value::String(arg) = expr_as_value(arg)? else {
					return None;
				};
				let parsed = super::cidr::IP::new(&arg)?;
				Some(Expr::Inline(Value::Object(OpaqueValue::new(parsed))))
			},
			"duration" | "timestamp" if c.args.len() == 1 && c.target.is_none() => {
				let Expr::Inline(_) = &c.args[0].expr else {
					return None;
				};
				let call = IdedExpr {
					id: 0,
					expr: Expr::Call(c.clone()),
				};
				// An invalid constant is left to fail when it is evaluated.
				let ctx = Context::default();
				let value = Value::resolve(&call, &ctx, &DefaultVariableResolver).ok()?;
				Some(Expr::Inline(value.as_static()))
			},
			"matches" if c.args.len() == 1 && c.target.is_some() => {
				Self::precompile_regex("precompiled_matches", c)
			},
			"regexReplace" if c.args.len() == 2 && c.target.is_some() => {
				Self::precompile_regex("precompiled_replace", c)
			},
			"regexReplaceAll" if c.args.len() == 2 && c.target.is_some() => {
				Self::precompile_regex("precompiled_replace_all", c)
			},
			_ => None,
		}
	}

	/// Compiles the constant regex that is the first argument of `c`. The call is inverted to be
	/// `regex.func_name(string, ..)` instead of `string.matches(regex, ..)`.
	fn precompile_regex(func_name: &str, c: &CallExpr) -> Option<Expr> {
		let IdedExpr { id, expr } = c.args.first()?;
		let Expr::Inline(Value::String(pattern)) = expr else {
			return None;
		};
		// TODO: translate regex compile failures into inlined failures
		let regex = PrecompileRegex(regex::Regex::new(pattern).ok()?);
		let mut args = c.args.clone();
		args[0] = *c.target.clone()?;
		Some(Expr::Call(CallExpr {
			func_name: func_name.to_string(),
			target: Some(Box::new(IdedExpr {
				id: *id,
				expr: Expr::Inline(Value::Object(OpaqueValue::new(regex))),
			})),
			args,
		}))
	}
}
impl cel::Optimizer for DefaultOptimizer {
	fn optimize(&self, expr: &Expr) -> Option<Expr> {
		match expr {
			Expr::Select(s) => self.specialize_member(s),
			Expr::Call(c) => self.specialize_call(c),
			_ => None,
		}
	}
}

fn expr_as_value(e: IdedExpr) -> Option<Value<'static>> {
	match e.expr {
		Expr::Literal(l) => Some(Value::from(l)),
		Expr::Inline(l) => Some(l),
		_ => None,
	}
}

#[derive(Debug, Serialize)]
struct PrecompileRegex(#[serde(with = "serde_regex")] regex::Regex);
crate::impl_opaque!(PrecompileRegex, "precompiled_regex");
impl PartialEq for PrecompileRegex {
	fn eq(&self, other: &Self) -> bool {
		self.0.as_str() == other.0.as_str()
	}
}
impl Eq for PrecompileRegex {}

impl PrecompileRegex {
	crate::impl_functions! {{}, {}}
	fn load<'b>(ftx: &'b FunctionContext<'_, '_>) -> Result<&'b regex::Regex, ExecutionError> {
		let (got, regex) = match &ftx.this {
			Some(Value::Object(obj)) => (obj.type_name(), obj.downcast_ref::<Self>()),
			Some(this) => (this.type_of().as_str(), None),
			None => return Err(ExecutionError::missing_argument_or_target()),
		};
		match regex {
			Some(regex) => Ok(&regex.0),
			None => Err(ExecutionError::UnexpectedType {
				got,
				want: "precompiled_regex",
			}),
		}
	}
	pub fn precompiled_matches<'a>(ftx: &mut FunctionContext<'a, '_>) -> ResolveResult<'a> {
		let regex = Self::load(ftx)?;
		let Value::String(val) = ftx.value(0)? else {
			return Err(ExecutionError::no_such_key("todo"));
		};
		Ok(Value::Bool(regex.is_match(&val)))
	}
	pub fn precompiled_replace<'a>(ftx: &mut FunctionContext<'a, '_>) -> ResolveResult<'a> {
		let regex = Self::load(ftx)?;
		let val: StringValue = ftx.arg(0)?;
		let replacement: StringValue = ftx.arg(1)?;
		Ok(regex.replace(&val, &*replacement).into_owned().into())
	}
	pub fn precompiled_replace_all<'a>(ftx: &mut FunctionContext<'a, '_>) -> ResolveResult<'a> {
		let regex = Self::load(ftx)?;
		let val: StringValue = ftx.arg(0)?;
		let replacement: StringValue = ftx.arg(1)?;
		Ok(regex.replace_all(&val, &*replacement).into_owned().into())
	}
}
