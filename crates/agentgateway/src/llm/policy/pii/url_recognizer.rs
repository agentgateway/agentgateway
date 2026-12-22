use super::pattern_recognizer::PatternRecognizer;
use super::recognizer::Recognizer;
use super::recognizer_result::RecognizerResult;

pub struct UrlRecognizer {
	recognizer: PatternRecognizer,
}

impl UrlRecognizer {
	pub fn new() -> Self {
		let mut recognizer = PatternRecognizer::new(
			"URL",
			vec!["url".to_string(), "website".to_string(), "link".to_string()],
		);
		// `'` is left out of the body so a single-quoted URL ends at the quote
		recognizer.add_pattern(
			"URL",
			r"(?i)(?:[a-z][a-z0-9+.\-]+://[\p{L}\p{N}\[_]|\bwww[0-9]{0,3}\.[\p{L}\p{N}])[\p{L}\p{N}\-._~:/?#\[\]@!$&()*+,;=%]*",
			0.6,
		);
		Self { recognizer }
	}
}

impl Recognizer for UrlRecognizer {
	fn recognize(&self, text: &str) -> Vec<RecognizerResult> {
		let mut results = self.recognizer.recognize(text);
		for result in &mut results {
			let url = trim_url_end(&result.matched);
			result.end = result.start + url.len();
			result.matched.truncate(url.len());
		}
		results
	}
	fn name(&self) -> &str {
		self.recognizer.name()
	}
}

fn trim_url_end(url: &str) -> &str {
	let excess = |open: u8, close: u8| {
		let count = |byte: u8| url.bytes().filter(|&b| b == byte).count();
		count(close).saturating_sub(count(open))
	};
	let (mut parens, mut brackets) = (excess(b'(', b')'), excess(b'[', b']'));
	let mut end = url.len();
	loop {
		match url.as_bytes()[..end].last() {
			Some(b'.' | b',' | b';' | b':' | b'!' | b'?' | b'*') => {},
			Some(b')') if parens > 0 => parens -= 1,
			Some(b']') if brackets > 0 => brackets -= 1,
			_ => return &url[..end],
		}
		end -= 1;
	}
}
