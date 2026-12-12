use regex::Regex;

use super::numeric::{continues_number, extends_digit_groups};
use super::recognizer::Recognizer;
use super::recognizer_result::RecognizerResult;

/// Longer rejected matches are skipped whole to keep unbounded patterns linear.
const MAX_RETRY_LEN: usize = 64;

/// How strictly a numeric match must be separated from neighbouring digits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Boundary {
	/// Only what the regex itself enforces.
	#[default]
	Regex,
	/// Not glued to a digit or joined to one by a decimal point.
	Number,
	/// `Number`, and a spaced match must not border another spaced digit group.
	NumberGroup,
}

/// Per-pattern match filters. A match failing any filter is dropped.
#[derive(Clone, Copy, Debug, Default)]
pub struct PatternOptions {
	/// Returns false to drop the matched text.
	pub validator: Option<fn(&str) -> bool>,
	pub boundary: Boundary,
}

#[derive(Debug)]
pub struct Pattern {
	#[allow(dead_code)]
	pub name: String,
	pub regex: Regex,
	pub score: f32,
	pub options: PatternOptions,
}

pub struct PatternRecognizer {
	patterns: Vec<Pattern>,
	#[allow(dead_code)]
	context: Vec<String>,
	entity_type: String,
}

impl PatternRecognizer {
	pub fn new(entity_type: &str, context: Vec<String>) -> Self {
		Self {
			patterns: Vec::new(),
			context,
			entity_type: entity_type.to_string(),
		}
	}

	/// Adds a pattern with no match filters.
	pub fn add_pattern(&mut self, name: &str, regex: &str, score: f32) {
		self.add_pattern_with(name, regex, score, PatternOptions::default());
	}

	/// Adds a pattern whose matches must also pass `options`.
	pub fn add_pattern_with(&mut self, name: &str, regex: &str, score: f32, options: PatternOptions) {
		let pattern = Pattern {
			name: name.to_string(),
			regex: Regex::new(regex).unwrap(),
			score,
			options,
		};
		self.patterns.push(pattern);
	}

	fn accepts(&self, options: &PatternOptions, text: &str, matched: &regex::Match) -> bool {
		let (start, end) = (matched.start(), matched.end());
		let bounded = match options.boundary {
			Boundary::Regex => true,
			Boundary::Number => !continues_number(text, start, end),
			Boundary::NumberGroup => {
				!continues_number(text, start, end) && !extends_digit_groups(text, start, end)
			},
		};
		bounded
			&& options
				.validator
				.is_none_or(|valid| valid(matched.as_str()))
	}
}

impl Recognizer for PatternRecognizer {
	fn recognize(&self, text: &str) -> Vec<RecognizerResult> {
		let mut results = Vec::new();
		for pattern in &self.patterns {
			let mut at = 0;
			while at <= text.len()
				&& let Some(matched) = pattern.regex.find_at(text, at)
			{
				if !matched.is_empty() && self.accepts(&pattern.options, text, &matched) {
					results.push(RecognizerResult {
						entity_type: self.entity_type.clone(),
						matched: matched.as_str().to_string(),
						start: matched.start(),
						end: matched.end(),
						score: pattern.score,
					});
					at = matched.end();
				} else if matched.len() > MAX_RETRY_LEN {
					at = matched.end();
				} else {
					// a rejected candidate must not hide a valid one that overlaps it
					let first_char = text[matched.start()..].chars().next();
					at = matched.start() + first_char.map_or(1, char::len_utf8);
				}
			}
		}
		results
	}
	fn name(&self) -> &str {
		&self.entity_type
	}
}

// Tests are now in the parent module's tests.rs file
