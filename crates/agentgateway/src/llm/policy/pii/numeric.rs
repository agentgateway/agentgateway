/// True when the span touches a digit or a decimal point joining one (`1.234`, `234.5`).
pub fn continues_number(text: &str, start: usize, end: usize) -> bool {
	fn joins(mut neighbours: impl Iterator<Item = char>) -> bool {
		match neighbours.next() {
			Some('.') => neighbours.next().is_some_and(|c| c.is_ascii_digit()),
			Some(c) => c.is_ascii_digit(),
			None => false,
		}
	}
	joins(text[..start].chars().rev()) || joins(text[end..].chars())
}

/// True when a spaced match borders another spaced digit group (`9 111 222`).
pub fn extends_digit_groups(text: &str, start: usize, end: usize) -> bool {
	let (before, matched, after) = (&text[..start], &text[start..end], &text[end..]);
	let group_before = matches!(before.as_bytes(), [.., digit, b' '] if digit.is_ascii_digit());
	let group_after = matches!(after.as_bytes(), [b' ', digit, ..] if digit.is_ascii_digit());
	matched.contains(' ') && (group_before || group_after)
}
