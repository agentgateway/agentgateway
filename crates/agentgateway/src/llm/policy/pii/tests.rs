use crate::llm::policy::pii::email_recognizer::EmailRecognizer;
use crate::llm::policy::pii::phone_recognizer::PhoneRecognizer;
use crate::llm::policy::pii::recognizer::Recognizer;
use crate::llm::policy::pii::url_recognizer::UrlRecognizer;
use crate::llm::policy::pii::{recognizer_result, *};

#[test]
fn test_recognize() {
	let text = "Contact us at support@example.com, call (123) 456-7890, or visit https://example.com for more info. Or try info@domain.org, +1-800-555-1234, and http://another-site.org.";

	// Create recognizers
	let url_recognizer = UrlRecognizer::new();
	let email_recognizer = EmailRecognizer::new();
	let phone_recognizer = PhoneRecognizer::new();

	// Use trait objects for polymorphism
	let recognizers: Vec<&dyn Recognizer> =
		vec![&url_recognizer, &email_recognizer, &phone_recognizer];

	for recognizer in recognizers {
		let results = recognizer.recognize(text);
		println!("Results for {}:", recognizer.name());
		for result in results {
			println!(
				"  [{}-{}] {} (score: {})",
				result.start, result.end, result.matched, result.score
			);
		}
	}
}

#[test]
fn test_email_recognizer() {
	let recognizer = EmailRecognizer::new();

	// Test valid email addresses
	let text = "Contact us at test@example.com or support@mail.domain.org.";
	let results = recognizer.recognize(text);

	assert_eq!(results.len(), 2);
	assert_eq!(results[0].matched, "test@example.com");
	assert_eq!(results[1].matched, "support@mail.domain.org");
	assert!(results[0].score > 0.0);
	assert!(results[1].score > 0.0);
}

#[test]
fn test_phone_recognizer() {
	let recognizer = PhoneRecognizer::new();

	// Test various phone number formats
	let text = "Call us at (123) 456-7890 or +1-800-555-1234 or 555.123.4567 end.";
	let results = recognizer.recognize(text);

	let matched: Vec<(&str, &str)> = results
		.iter()
		.map(|r| (r.matched.as_str(), &text[r.start..r.end]))
		.collect();
	assert_eq!(
		matched,
		vec![
			("(123) 456-7890", "(123) 456-7890"),
			("+1-800-555-1234", "+1-800-555-1234"),
			("555.123.4567", "555.123.4567"),
		]
	);
}

#[test]
fn test_phone_recognizer_does_not_cross_line_breaks() {
	let recognizer = PhoneRecognizer::new();
	let text = "Call (212) 555-0100\n123 in the next line";

	let results = recognizer.recognize(text);

	assert!(
		results
			.iter()
			.any(|result| result.matched == "(212) 555-0100"),
		"expected the phone number before the line break to be recognized, got {results:?}"
	);
}

#[test]
fn test_phone_recognizer_adjacent_numbers() {
	let recognizer = PhoneRecognizer::new();
	let cases: &[(&str, &[&str])] = &[
		(
			"numbers: 212-555-0100 1-800-555-1234 done",
			&["212-555-0100", "1-800-555-1234"],
		),
		(
			"numbers: 212-555-0100 +1-800-555-1234 done",
			&["212-555-0100", "+1-800-555-1234"],
		),
		(
			"+1 212 555 0100 +44 20 7946 0958",
			&["+1 212 555 0100", "+44 20 7946 0958"],
		),
		(
			"212-555-0100,646-555-0199",
			&["212-555-0100", "646-555-0199"],
		),
		(
			"212-555-0100, +1-646-555-0199",
			&["212-555-0100", "+1-646-555-0199"],
		),
		(
			"212-555-0100;646-555-0199",
			&["212-555-0100", "646-555-0199"],
		),
		(
			"212-555-0100; +1 646 555 0199",
			&["212-555-0100", "+1 646 555 0199"],
		),
		(
			"212-555-0100\t646-555-0199",
			&["212-555-0100", "646-555-0199"],
		),
		(
			"212-555-0100\t+1-646-555-0199",
			&["212-555-0100", "+1-646-555-0199"],
		),
		(
			"(212) 555-0100 (646) 555-0199",
			&["(212) 555-0100", "(646) 555-0199"],
		),
		(
			"(212) 555-0100, (646) 555-0199",
			&["(212) 555-0100", "(646) 555-0199"],
		),
		(
			"+1 (212) 555-0100 +1 (646) 555-0199",
			&["+1 (212) 555-0100", "+1 (646) 555-0199"],
		),
		(
			"212.555.0100 646.555.0199",
			&["212.555.0100", "646.555.0199"],
		),
		(
			"212-555-0100 / 646-555-0199",
			&["212-555-0100", "646-555-0199"],
		),
		(
			"call 212-555-0100 or +1-646-555-0199 or (718) 555-0142.",
			&["212-555-0100", "+1-646-555-0199", "(718) 555-0142"],
		),
		(
			"212-555-0100 646-555-0199 718-555-0142",
			&["212-555-0100", "646-555-0199", "718-555-0142"],
		),
	];
	let failures: Vec<_> = cases
		.iter()
		.filter_map(|(text, want)| {
			let spans: Vec<&str> = recognizer
				.recognize(text)
				.iter()
				.map(|r| &text[r.start..r.end])
				.collect();
			(spans != *want).then(|| format!("{text:?}: got {spans:?}, want {want:?}"))
		})
		.collect();
	assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[test]
fn test_url_recognizer() {
	let recognizer = UrlRecognizer::new();

	// Test various URL formats
	let text = "Visit https://example.com or http://another-site.org or www.test.com";
	let results = recognizer.recognize(text);

	assert!(results.len() >= 2);
	// Check that we found URLs
	let matched_urls: Vec<&str> = results.iter().map(|r| r.matched.as_str()).collect();
	assert!(
		matched_urls
			.iter()
			.any(|&s| s.contains("https://example.com"))
	);
	assert!(
		matched_urls
			.iter()
			.any(|&s| s.contains("http://another-site.org"))
	);
}

#[test]
fn test_credit_card_recognizer() {
	let recognizer = credit_card_recognizer::CreditCardRecognizer::new();

	let text =
		"Valid cards: 4111-1111-1111-1111 and 5555-5555-5555-4444. Invalid card: 4111-1111-1111-1112";
	let results = recognizer.recognize(text);

	let matches: Vec<&str> = results
		.iter()
		.map(|result| result.matched.as_str())
		.collect();
	assert_eq!(matches, vec!["4111-1111-1111-1111", "5555-5555-5555-4444"]);
}

#[test]
fn test_credit_card_recognizer_next_to_non_ascii_text() {
	let recognizer = credit_card_recognizer::CreditCardRecognizer::new();

	let found = |text: &str| -> Vec<String> {
		recognizer
			.recognize(text)
			.iter()
			.map(|r| text[r.start..r.end].to_string())
			.collect()
	};
	for text in [
		"카드번호는 4111-1111-1111-1111입니다",
		"카드번호4111-1111-1111-1111",
		"カード番号は4111-1111-1111-1111です",
		"我的卡号是4111-1111-1111-1111。",
	] {
		assert_eq!(found(text), ["4111-1111-1111-1111"], "{text}");
	}
	for number in [
		"5555555555554444",
		"6011111111111117",
		"378282246310005",
		"1000-0000-0000-0008",
	] {
		assert_eq!(found(&format!("번호는 {number}입니다")), [number]);
	}
	for text in [
		"번호는 4111-1111-1111-1112입니다",
		"order_4111-1111-1111-1111",
		"4111-1111-1111-1111abc",
		"94111-1111-1111-1111",
	] {
		assert!(found(text).is_empty(), "{text}");
	}
}

#[test]
fn test_ssn_recognizer() {
	let recognizer = us_ssn_recognizer::UsSsnRecognizer::new();

	// Test SSN patterns (using test numbers)
	let text = "SSN: 123-45-6789 or 987-65-4321";
	let results = recognizer.recognize(text);

	// Should find SSN patterns
	assert!(!results.is_empty());
	for result in results {
		assert!(result.score > 0.0);
		assert!(result.matched.contains("-"));
	}
}

#[test]
fn test_ca_sin_recognizer() {
	let recognizer = ca_sin_recognizer::CaSinRecognizer::new();

	// Test formatted SINs with hyphens (using test numbers)
	let text = "SIN: 123-456-789 or 987-654-321";
	let results = recognizer.recognize(text);

	// Should find formatted SIN patterns
	assert!(!results.is_empty());
	for result in results {
		assert!(result.score > 0.0);
		assert!(result.matched.contains("-"));
		// Verify it's 9 digits with hyphens
		let digits_only: String = result
			.matched
			.chars()
			.filter(|c| c.is_ascii_digit())
			.collect();
		assert_eq!(digits_only.len(), 9);
	}
}

#[test]
fn test_ca_sin_recognizer_formatted_with_spaces() {
	let recognizer = ca_sin_recognizer::CaSinRecognizer::new();

	// Test formatted SINs with spaces
	let text = "SIN: 123 456 789 or 987 654 321";
	let results = recognizer.recognize(text);

	// Should find formatted SIN patterns
	assert!(!results.is_empty());
	for result in results {
		assert!(result.score > 0.0);
		// Verify it's 9 digits
		let digits_only: String = result
			.matched
			.chars()
			.filter(|c| c.is_ascii_digit())
			.collect();
		assert_eq!(digits_only.len(), 9);
	}
}

#[test]
fn test_ca_sin_recognizer_unformatted() {
	let recognizer = ca_sin_recognizer::CaSinRecognizer::new();

	// Test unformatted SINs (using test numbers)
	let text = "SIN: 123456789 or 987654321";
	let results = recognizer.recognize(text);

	// Should find unformatted SIN patterns (lower confidence)
	assert!(!results.is_empty());
	for result in results {
		assert!(result.score > 0.0);
		// Verify it's exactly 9 digits
		assert_eq!(result.matched.len(), 9);
		assert!(result.matched.chars().all(|c| c.is_ascii_digit()));
	}
}

#[test]
fn test_ca_sin_recognizer_mixed_formats() {
	let recognizer = ca_sin_recognizer::CaSinRecognizer::new();

	// Test mixed formats
	let text = "SINs: 123-456-789, 987 654 321, and 456789012";
	let results = recognizer.recognize(text);

	// Should find all three formats
	assert!(results.len() >= 3);

	let matched_texts: Vec<&str> = results.iter().map(|r| r.matched.as_str()).collect();

	// Check for formatted with hyphens
	assert!(matched_texts.contains(&"123-456-789"));
	// Check for formatted with spaces
	assert!(matched_texts.contains(&"987 654 321"));
	// Check for unformatted
	assert!(matched_texts.contains(&"456789012"));

	// Verify scores: formatted should have higher confidence
	for result in results {
		if result.matched.contains("-") || result.matched.contains(" ") {
			assert!(
				result.score >= 0.7,
				"Formatted SIN should have score >= 0.7, got {}",
				result.score
			);
		} else {
			assert!(
				result.score >= 0.3,
				"Unformatted SIN should have score >= 0.3, got {}",
				result.score
			);
		}
	}
}

#[test]
fn test_pattern_recognizer() {
	let mut recognizer = pattern_recognizer::PatternRecognizer::new("TEST", vec!["test".to_string()]);
	recognizer.add_pattern("test", r"\btest\b", 1.0);
	let results = recognizer.recognize("this is a test string");
	assert_eq!(
		results,
		vec![recognizer_result::RecognizerResult {
			entity_type: "TEST".to_string(),
			matched: "test".to_string(),
			start: 10,
			end: 14,
			score: 1.0,
		}]
	);
}

#[test]
fn test_multiple_recognizers() {
	let text = "User: john.doe@example.com, Phone: (555) 123-4567, Website: https://example.com, Card: 4111-1111-1111-1111, SSN: 123-45-6789";

	let email_recognizer = EmailRecognizer::new();
	let phone_recognizer = PhoneRecognizer::new();
	let url_recognizer = UrlRecognizer::new();
	let cc_recognizer = credit_card_recognizer::CreditCardRecognizer::new();
	let ssn_recognizer = us_ssn_recognizer::UsSsnRecognizer::new();

	let recognizers: Vec<&dyn Recognizer> = vec![
		&email_recognizer,
		&phone_recognizer,
		&url_recognizer,
		&cc_recognizer,
		&ssn_recognizer,
	];

	let mut total_results = 0;
	for recognizer in recognizers {
		let results = recognizer.recognize(text);
		total_results += results.len();

		// Each recognizer should find at least one match
		assert!(
			!results.is_empty(),
			"{} found no matches",
			recognizer.name()
		);

		for result in results {
			assert!(
				result.score > 0.0,
				"Score should be positive for {}",
				recognizer.name()
			);
			assert!(
				!result.matched.is_empty(),
				"Match should not be empty for {}",
				recognizer.name()
			);
		}
	}

	// Should find multiple types of PII
	assert!(
		total_results >= 5,
		"Expected at least 5 total matches, got {total_results}"
	);
}
