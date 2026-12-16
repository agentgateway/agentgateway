use std::cmp::Ordering;

use cel::context::{SingleVarResolver, VariableResolver};
use cel::extractors::{Argument, This};
use cel::objects::{ListValue, ValueType};
use cel::{Context, ExecutionError, FunctionContext, ResolveResult, Value};

pub fn insert_all(ctx: &mut Context) {
	ctx.add_function("slice", slice);
	ctx.add_function("distinct", distinct);
	ctx.add_function("reverse", reverse);
	ctx.add_function("sort", sort);
	ctx.add_function("sortBy", sort_by);
}

fn load_list<'a>(
	ftx: &FunctionContext<'a, '_>,
	this: This,
) -> Result<ListValue<'a>, ExecutionError> {
	match this.load_value(ftx)? {
		Value::List(list) => Ok(list),
		v => Err(v.error_expected_type(ValueType::List)),
	}
}

fn new_list<'a>(items: Vec<Value<'a>>) -> Value<'a> {
	Value::List(ListValue::PartiallyOwned(items.into()))
}

/// `[1, 2, 3, 4].slice(1, 3) == [2, 3]`
fn slice<'a>(
	ftx: &mut FunctionContext<'a, '_>,
	this: This,
	start: Argument,
	end: Argument,
) -> ResolveResult<'a> {
	let list = load_list(ftx, this)?;
	let start = start.load(ftx)?.as_signed()?;
	let end = end.load(ftx)?.as_signed()?;
	let invalid = |reason: String| ftx.error(format!("cannot slice({start}, {end}), {reason}"));
	if start < 0 || end < 0 {
		return Err(invalid("negative indexes not supported".to_owned()));
	}
	if start > end {
		return Err(invalid(
			"start index must be less than or equal to end index".to_owned(),
		));
	}
	let items = list.as_ref();
	let Some(sliced) = items.get(start as usize..end as usize) else {
		return Err(invalid(format!("list is length {}", items.len())));
	};
	Ok(new_list(sliced.to_vec()))
}

/// `[1, 2, 1].distinct() == [1, 2]`, keeping the first occurrence of each element.
fn distinct<'a>(ftx: &mut FunctionContext<'a, '_>, this: This) -> ResolveResult<'a> {
	let list = load_list(ftx, this)?;
	let mut unique: Vec<Value<'a>> = Vec::new();
	for item in list.as_ref() {
		if !unique.contains(item) {
			unique.push(item.clone());
		}
	}
	Ok(new_list(unique))
}

/// `[1, 2, 3].reverse() == [3, 2, 1]`
fn reverse<'a>(ftx: &mut FunctionContext<'a, '_>, this: This) -> ResolveResult<'a> {
	let list = load_list(ftx, this)?;
	Ok(new_list(list.as_ref().iter().rev().cloned().collect()))
}

/// `[3, 1, 2].sort() == [1, 2, 3]`. Elements must all be of one comparable type.
fn sort<'a>(ftx: &mut FunctionContext<'a, '_>, this: This) -> ResolveResult<'a> {
	let list = load_list(ftx, this)?;
	let mut items = list.as_ref().to_vec();
	sort_by_key(ftx, &mut items, |v| v)?;
	Ok(new_list(items))
}

/// `[{'n': 2}, {'n': 1}].sortBy(e, e.n)` sorts by the key computed for each element. Elements with
/// equal keys keep their order.
fn sort_by<'a, 'rf>(
	ftx: &mut FunctionContext<'a, 'rf>,
	this: This,
	ident: Argument,
	expr: Argument,
) -> ResolveResult<'a> {
	let list = load_list(ftx, this)?;
	let ident = ident.load_identifier(ftx)?;
	let expr = expr.load_expression(ftx)?;
	let vars: &'rf dyn VariableResolver<'a> = ftx.vars();
	let mut keyed = Vec::with_capacity(list.as_ref().len());
	for item in list.as_ref() {
		let resolver = SingleVarResolver::<'a, 'rf>::new(vars, ident, item.clone());
		let key = Value::resolve(expr, ftx.ptx, &resolver)?;
		keyed.push((key, item.clone()));
	}
	sort_by_key(ftx, &mut keyed, |(k, _)| k)?;
	Ok(new_list(keyed.into_iter().map(|(_, v)| v).collect()))
}

/// Stable sort of `items` by `key`. Keys must all be of one comparable type, as in cel-go.
fn sort_by_key<T>(
	ftx: &FunctionContext,
	items: &mut [T],
	key: impl Fn(&T) -> &Value<'_>,
) -> Result<(), ExecutionError> {
	// Checking every key against the first up front rules out mixed types and NaN, so the sort
	// below only sees a total order.
	if let Some(first) = items.first().map(&key) {
		for item in items.iter() {
			let k = key(item);
			if std::mem::discriminant(k) != std::mem::discriminant(first) {
				return Err(ftx.error("list elements must have the same type"));
			}
			if k.partial_cmp(first).is_none() {
				return Err(ftx.error("list elements must be comparable"));
			}
		}
	}
	items.sort_by(|a, b| key(a).partial_cmp(key(b)).unwrap_or(Ordering::Equal));
	Ok(())
}
