use crate::llm::policy::pii::pattern_recognizer::{Boundary, PatternOptions, PatternRecognizer};
use crate::llm::policy::pii::recognizer::Recognizer;

pub struct UsSsnRecognizer {
	recognizer: PatternRecognizer,
}

impl UsSsnRecognizer {
	pub fn new() -> Self {
		let mut recognizer = PatternRecognizer::new(
			"SSN",
			vec![
				"social".to_string(),
				"security".to_string(),
				"ssn".to_string(),
				"ssns".to_string(),
				"ssid".to_string(),
			],
		);
		let options = PatternOptions {
			validator: Some(is_valid_ssn),
			boundary: Boundary::Number,
		};
		recognizer.add_pattern_with("SSN_UNFORMATTED", r"\b[0-9]{9}\b", 0.05, options);
		// separators must be the same, `101.25 2028` is not an SSN
		recognizer.add_pattern_with(
			"SSN_FORMATTED",
			r"\b[0-9]{3}(?:-[0-9]{2}-|\.[0-9]{2}\.| [0-9]{2} )[0-9]{4}\b",
			0.5,
			options,
		);

		Self { recognizer }
	}
}

impl Recognizer for UsSsnRecognizer {
	fn recognize(&self, text: &str) -> Vec<super::recognizer_result::RecognizerResult> {
		self.recognizer.recognize(text)
	}
	fn name(&self) -> &str {
		self.recognizer.name()
	}
}

/// SSA rules (POMS RM 10201.035). The 900 series is never assigned, so ITINs are not matched.
fn is_valid_ssn(value: &str) -> bool {
	let digits: String = value.chars().filter(char::is_ascii_digit).collect();
	if digits.len() != 9 {
		return false;
	}
	let (area, group, serial) = (&digits[..3], &digits[3..5], &digits[5..]);
	area != "000" && area != "666" && !area.starts_with('9') && group != "00" && serial != "0000"
}
