pub(super) fn properties<'e>(
	exp: &'e cel::common::ast::Expr,
	all: &mut Vec<Vec<&'e str>>,
	path: &mut Vec<&'e str>,
) {
	use cel::common::ast::Expr::*;
	match exp {
		Unspecified => {},
		Optimized { original, .. } => properties(&original.expr, all, path),
		Call(call) => {
			// A Call produces a computed value, so any outer Select chain we inherited
			// does not name a property on Idents inside the call. Drop it so e.g.
			// `a["b"].c` tracks `a`, not `a.c`.
			path.clear();
			if let Some(t) = &call.target {
				properties(&t.expr, all, path)
			}
			for arg in &call.args {
				properties(&arg.expr, all, path)
			}
		},
		Select(e) => {
			path.insert(0, e.field.as_ref());
			properties(&e.operand.expr, all, path);
		},
		Comprehension(call) => {
			properties(&call.iter_range.expr, all, path);
			{
				let v = &call.iter_var;
				if !v.starts_with("@") {
					path.insert(0, v.as_str());
					all.push(path.clone());
					path.clear();
				}
			}
			properties(&call.loop_step.expr, all, path);
		},
		List(e) => {
			for elem in &e.elements {
				properties(&elem.expr, all, path);
			}
		},
		Map(v) => {
			for entry in &v.entries {
				match &entry.expr {
					cel::common::ast::EntryExpr::StructField(field) => {
						properties(&field.value.expr, all, path);
					},
					cel::common::ast::EntryExpr::MapEntry(map_entry) => {
						properties(&map_entry.key.expr, all, path);
						properties(&map_entry.value.expr, all, path);
					},
				}
			}
		},
		Struct(v) => {
			for entry in &v.entries {
				match &entry.expr {
					cel::common::ast::EntryExpr::StructField(field) => {
						properties(&field.value.expr, all, path);
					},
					cel::common::ast::EntryExpr::MapEntry(map_entry) => {
						properties(&map_entry.key.expr, all, path);
						properties(&map_entry.value.expr, all, path);
					},
				}
			}
		},
		Literal(_) => {},
		Inline(_) => {},
		Ident(v) => {
			if !v.starts_with("@") {
				path.insert(0, v.as_str());
				all.push(path.clone());
				path.clear();
			}
		},
	}
}
