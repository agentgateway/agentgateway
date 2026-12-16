use chrono::Duration;
use nom::IResult;
use nom::branch::alt;
use nom::bytes::complete::tag;
use nom::character::complete::char;
use nom::combinator::{map, opt};
use nom::multi::many1;
use nom::number::complete::recognize_float_or_exceptions;

/// Parses a duration string into a [`Duration`]. Duration strings support the
/// following grammar:
///
/// DurationString -> Sign? Number Unit String?
/// Sign           -> '-'
/// Number         -> Digit+ ('.' Digit+)?
/// Digit          -> '0' | '1' | '2' | '3' | '4' | '5' | '6' | '7' | '8' | '9'
/// Unit           -> 'h' | 'm' | 's' | 'ms' | 'us' | 'ns'
/// String         -> DurationString
///
/// # Examples
/// - `1h` parses as 1 hour
/// - `1.5h` parses as 1 hour and 30 minutes
/// - `1h30m` parses as 1 hour and 30 minutes
/// - `1h30m1s` parses as 1 hour, 30 minutes, and 1 second
/// - `1ms` parses as 1 millisecond
/// - `1.5ms` parses as 1 millisecond and 500 microseconds
/// - `1ns` parses as 1 nanosecond
/// - `1.5ns` parses as 1 nanosecond (sub-nanosecond durations not supported)
pub fn parse_duration(i: &str) -> IResult<&str, Duration> {
	let (i, neg) = opt(parse_negative)(i)?;
	if i == "0" {
		return Ok((i, Duration::zero()));
	}
	let (i, components) = many1(parse_number_unit)(i)?;
	let mut duration = Duration::zero();
	for component in components {
		duration = match duration.checked_add(&component) {
			Some(duration) => duration,
			None => return Err(too_large(i)),
		};
	}
	Ok((i, duration * if neg.is_some() { -1 } else { 1 }))
}

fn too_large(i: &str) -> nom::Err<nom::error::Error<&str>> {
	nom::Err::Failure(nom::error::Error::new(i, nom::error::ErrorKind::TooLarge))
}

enum Unit {
	Nanosecond,
	Microsecond,
	Millisecond,
	Second,
	Minute,
	Hour,
}

impl Unit {
	/// The unit in nanoseconds, as `(factor, power)`: `factor * 10^power`.
	fn nanos(&self) -> (u8, i64) {
		match self {
			Unit::Nanosecond => (1, 0),
			Unit::Microsecond => (1, 3),
			Unit::Millisecond => (1, 6),
			Unit::Second => (1, 9),
			Unit::Minute => (6, 10),
			Unit::Hour => (36, 11),
		}
	}
}

/// A number and its unit. The number is any float `nom` recognizes, as
/// `nom::number::complete::double` does, so the syntax accepted is that of
/// `double`, but its value is converted exactly.
fn parse_number_unit(i: &str) -> IResult<&str, Duration> {
	let (i, number) = recognize_float_or_exceptions(i)?;
	let (i, unit) = parse_unit(i)?;
	match to_duration(number, unit) {
		Some(duration) => Ok((i, duration)),
		None => Err(too_large(i)),
	}
}

fn parse_negative(i: &str) -> IResult<&str, ()> {
	let (i, _): (&str, char) = char('-')(i)?;
	Ok((i, ()))
}

fn parse_unit(i: &str) -> IResult<&str, Unit> {
	alt((
		map(tag("ms"), |_| Unit::Millisecond),
		map(tag("us"), |_| Unit::Microsecond),
		map(tag("ns"), |_| Unit::Nanosecond),
		map(char('h'), |_| Unit::Hour),
		map(char('m'), |_| Unit::Minute),
		map(char('s'), |_| Unit::Second),
	))(i)
}

/// `number` of `unit`, truncated toward zero to whole nanoseconds; `None` for
/// `nan`. A component past the range of a duration, `inf` included, is
/// clamped to `Duration::MAX`/`MIN` so the caller reports it as out of range.
fn to_duration(number: &str, unit: Unit) -> Option<Duration> {
	let (negative, magnitude) = match number.as_bytes().first() {
		Some(b'-') => (true, &number[1..]),
		Some(b'+') => (false, &number[1..]),
		_ => (false, number),
	};
	if magnitude.eq_ignore_ascii_case("nan") {
		return None;
	}
	let is_infinite =
		magnitude.eq_ignore_ascii_case("inf") || magnitude.eq_ignore_ascii_case("infinity");
	let nanos = if is_infinite {
		None
	} else {
		whole_nanos(magnitude, unit)
	};
	let past = if negative {
		Duration::MIN
	} else {
		Duration::MAX
	};
	let Some(nanos) = nanos.map(|n| if negative { -n } else { n }) else {
		return Some(past);
	};
	if !(MIN_NANOS..=MAX_NANOS).contains(&nanos) {
		return Some(past);
	}
	Some(
		Duration::seconds((nanos / 1_000_000_000) as i64)
			+ Duration::nanoseconds((nanos % 1_000_000_000) as i64),
	)
}

/// The whole nanoseconds in `magnitude` of `unit`, truncated toward zero, or
/// `None` past what an `i128` holds. `magnitude` is an unsigned decimal, with
/// an optional fraction and exponent: `12`, `1.5`, `.5`, `5.`, `1e-3`.
fn whole_nanos(magnitude: &str, unit: Unit) -> Option<i128> {
	let (mantissa, exponent) = match magnitude.find(['e', 'E']) {
		Some(at) => (&magnitude[..at], &magnitude[at + 1..]),
		None => (magnitude, ""),
	};
	let (integer, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
	// `number = digits * 10^-fraction.len() * 10^exponent`, and
	// `unit = factor * 10^power` nanoseconds.
	let mut digits: Vec<u8> = integer
		.bytes()
		.chain(fraction.bytes())
		.map(|b| b - b'0')
		.collect();
	if digits.iter().all(|&d| d == 0) {
		return Some(0);
	}
	let exponent = match exponent.parse::<i64>() {
		Ok(exponent) => exponent,
		Err(_) if exponent.is_empty() => 0,
		// Too many digits for an `i64`: far past any range, or far below a
		// nanosecond.
		Err(_) if exponent.starts_with('-') => return Some(0),
		Err(_) => return None,
	};
	let (factor, power) = unit.nanos();
	// `digits * factor`, as decimal digits.
	let mut carry = 0u32;
	for digit in digits.iter_mut().rev() {
		let product = u32::from(*digit) * u32::from(factor) + carry;
		*digit = (product % 10) as u8;
		carry = product / 10;
	}
	while carry > 0 {
		digits.insert(0, (carry % 10) as u8);
		carry /= 10;
	}
	// Then shifted by `10^shift`: the digits before the decimal point.
	let shift = exponent
		.saturating_add(power)
		.saturating_sub(fraction.len() as i64);
	let whole = (digits.len() as i64).saturating_add(shift).max(0);
	// Past the digits, each `0` multiplies a non-zero `nanos` by ten, so this
	// overflows, and ends, within 39 of them.
	let mut nanos = 0i128;
	let digits = digits.iter().copied().chain(std::iter::repeat(0));
	for digit in digits.take(usize::try_from(whole).unwrap_or(usize::MAX)) {
		nanos = nanos.checked_mul(10)?.checked_add(i128::from(digit))?;
	}
	Some(nanos)
}

/// The largest duration, in nanoseconds: the range of `google.protobuf.Duration`, about 10,000 years.
pub(crate) const MAX_NANOS: i128 = 315_576_000_000_999_999_999;
/// The most negative duration, in nanoseconds.
pub(crate) const MIN_NANOS: i128 = -MAX_NANOS;

/// Whether `d` is outside the range of a CEL duration, [`MIN_NANOS`] to [`MAX_NANOS`].
pub(crate) fn out_of_range(d: &Duration) -> bool {
	let nanos = i128::from(d.num_seconds()) * 1_000_000_000 + i128::from(d.subsec_nanos());
	!(MIN_NANOS..=MAX_NANOS).contains(&nanos)
}

/// Formats a [`Duration`] according to the CEL string conversion and protobuf
/// JSON representation: total seconds plus optional fractional seconds and an
/// `s` suffix.
pub fn format_duration(d: &Duration) -> Option<String> {
	let seconds = d.num_seconds();
	let nanos = d.subsec_nanos();
	let sign = if seconds < 0 || nanos < 0 { "-" } else { "" };
	let seconds = seconds.unsigned_abs();
	let nanos = nanos.unsigned_abs();

	if nanos == 0 {
		return Some(format!("{sign}{seconds}s"));
	}

	let fraction = format!("{nanos:09}");
	let fraction = fraction.trim_end_matches('0');
	Some(format!("{sign}{seconds}.{fraction}s"))
}

#[cfg(test)]
mod tests {
	use chrono::Duration;

	use crate::duration::{format_duration, parse_duration};

	fn assert_duration(input: &str, expected: Duration) {
		let (_, duration) = parse_duration(input).unwrap();
		assert_eq!(duration, expected, "{input}");
	}

	#[test]
	fn test_format_duration() {
		assert_eq!(format_duration(&Duration::zero()), Some("0s".to_string()));
		assert_eq!(
			format_duration(&(Duration::seconds(61) + Duration::milliseconds(500))),
			Some("61.5s".to_string())
		);
		assert_eq!(
			format_duration(&Duration::milliseconds(100)),
			Some("0.1s".to_string())
		);
		assert_eq!(
			format_duration(&(Duration::minutes(1) + Duration::milliseconds(1))),
			Some("60.001s".to_string())
		);
		assert_eq!(
			format_duration(&Duration::nanoseconds(1)),
			Some("0.000000001s".to_string())
		);
		assert_eq!(
			format_duration(&Duration::nanoseconds(-1)),
			Some("-0.000000001s".to_string())
		);
		assert_eq!(
			format_duration(&(Duration::seconds(-1) - Duration::milliseconds(500))),
			Some("-1.5s".to_string())
		);
		assert_eq!(
			format_duration(&Duration::nanoseconds(i64::MAX)),
			Some("9223372036.854775807s".to_string())
		);
		assert_eq!(
			format_duration(&Duration::nanoseconds(i64::MIN)),
			Some("-9223372036.854775808s".to_string())
		);
		assert_eq!(
			format_duration(&Duration::milliseconds(i64::MAX)),
			Some("9223372036854775.807s".to_string())
		);
	}

	macro_rules! assert_durations {
        ($($str:expr => $duration:expr),*$(,)?) => {
            #[test]
            fn test_durations() {
                $(
                    assert_duration($str, $duration);
                )*
            }
        };
    }

	assert_durations! {
			"1s" => Duration::seconds(1),
			"-1s" => Duration::seconds(-1),
			"1.1s" => Duration::seconds(1) + Duration::milliseconds(100),
			"1.5m" => Duration::minutes(1) + Duration::seconds(30),
			"1m1s" => Duration::minutes(1) + Duration::seconds(1),
			"1h1m1s" => Duration::hours(1) + Duration::minutes(1) + Duration::seconds(1),
			"1ms" => Duration::milliseconds(1),
			"1us" => Duration::microseconds(1),
			"1ns" => Duration::nanoseconds(1),
			"1.1ns" => Duration::nanoseconds(1),
			"1.123us" => Duration::microseconds(1) + Duration::nanoseconds(123),
			"4.02us" => Duration::nanoseconds(4020),
			"0s" => Duration::zero(),
			"0h0m0s" => Duration::zero(),
			"0h0m1s" => Duration::seconds(1),
			"0" => Duration::zero(),
			"-0" => Duration::zero(),
	}
}
