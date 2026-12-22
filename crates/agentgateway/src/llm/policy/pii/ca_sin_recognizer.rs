use crate::llm::policy::pii::checksum;
use crate::llm::policy::pii::pattern_recognizer::{Boundary, PatternOptions, PatternRecognizer};
use crate::llm::policy::pii::recognizer::Recognizer;

pub struct CaSinRecognizer {
	recognizer: PatternRecognizer,
}

impl CaSinRecognizer {
	pub fn new() -> Self {
		let mut recognizer = PatternRecognizer::new(
			"CA_SIN",
			vec!["sin".to_string(), "social insurance number".to_string()],
		);
		let options = PatternOptions {
			validator: Some(is_valid_sin),
			boundary: Boundary::Number,
		};
		recognizer.add_pattern_with(
			"CA_SIN_FORMATTED",
			r"\b[0-9]{3}(?:-[0-9]{3}-| [0-9]{3} )[0-9]{3}\b",
			0.7,
			options,
		);
		recognizer.add_pattern_with("CA_SIN_UNFORMATTED", r"\b[0-9]{9}\b", 0.3, options);

		Self { recognizer }
	}
}

impl Recognizer for CaSinRecognizer {
	fn recognize(&self, text: &str) -> Vec<super::recognizer_result::RecognizerResult> {
		self.recognizer.recognize(text)
	}
	fn name(&self) -> &str {
		self.recognizer.name()
	}
}

/// 8 is reserved for business numbers. 0 is kept, the CRA assigns it to individuals.
fn is_valid_sin(value: &str) -> bool {
	let digits = checksum::digits(value);
	checksum::luhn(value) && digits.first() != Some(&8) && digits.iter().any(|&d| d != 0)
}
