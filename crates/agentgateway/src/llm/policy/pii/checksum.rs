/// ASCII digits of `value`, skipping everything else.
pub fn digits(value: &str) -> Vec<u32> {
	value.chars().filter_map(|c| c.to_digit(10)).collect()
}

/// Luhn check ignoring spaces and hyphens. All zeros pass.
pub fn luhn(value: &str) -> bool {
	let mut checksum = 0;
	let mut double = false;
	let mut digits = 0;

	for byte in value.bytes().rev() {
		let mut digit = match byte {
			b'0'..=b'9' => u32::from(byte - b'0'),
			b'-' | b' ' => continue,
			_ => return false,
		};
		digits += 1;

		if double {
			digit *= 2;
			if digit > 9 {
				digit -= 9;
			}
		}

		checksum += digit;
		double = !double;
	}

	digits > 0 && checksum % 10 == 0
}
