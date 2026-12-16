//! Verify apache's htpasswd file
//!
//! Supports MD5, BCrypt, SHA1, Unix crypt

use std::borrow::Cow;
use std::collections::HashMap;
use std::str::FromStr;

use base64::prelude::BASE64_STANDARD;
use base64::Engine;
use sha1::{Digest, Sha1};
use subtle::ConstantTimeEq;

use crate::md5::APR1_ID;

pub mod md5;

static BCRYPT_IDS: [&str; 4] = ["$2a$", "$2b$", "$2x$", "$2y$"];
static SHA1_ID: &str = "{SHA}";
/// Highest accepted bcrypt cost; each increment doubles verification time.
const MAX_BCRYPT_COST: u32 = 14;

pub struct Htpasswd<'a>(HashMap<Cow<'a, str>, Hash<'a>>);

#[derive(Debug, Eq, PartialEq)]
pub enum Hash<'a> {
	MD5(MD5Hash<'a>),
	BCrypt(Cow<'a, str>),
	SHA1(Cow<'a, str>),
	Crypt(Cow<'a, str>),
}

#[derive(Debug, Eq, PartialEq)]
pub struct MD5Hash<'a> {
	pub salt: Cow<'a, str>,
	pub hash: Cow<'a, str>,
}

impl Htpasswd<'static> {
	pub fn new(bytes: &str) -> Htpasswd<'static> {
		let hashes = bytes
			.lines()
			.rev() // first instance of a user wins
			.filter(|line| !line.trim_start().starts_with('#'))
			.filter_map(|line| line.trim_end().split_once(':'))
			.map(|(username, hash)| (username, Hash::parse(hash)))
			.collect::<HashMap<_, _>>()
			.into_iter()
			.filter_map(|(username, hash)| Some((Cow::Owned(username.to_string()), hash?.to_owned())))
			.collect();
		Htpasswd(hashes)
	}
}

impl<'a> Htpasswd<'a> {
	pub fn check<S: AsRef<str>>(&self, username: S, password: S) -> bool {
		self
			.0
			.get(username.as_ref())
			.map(|hash| hash.check(password))
			.unwrap_or_default()
	}

	pub fn into_owned(self) -> Htpasswd<'static> {
		Htpasswd(
			self
				.0
				.into_iter()
				.map(|(username, hash)| (Cow::Owned(username.to_string()), hash.to_owned()))
				.collect(),
		)
	}
}

/// Compares two hash encodings in constant time, so an attacker cannot learn how many
/// leading bytes of the computed hash match the stored one through response timing.
fn constant_time_eq(computed: &str, stored: &str) -> bool {
	computed.as_bytes().ct_eq(stored.as_bytes()).into()
}

impl<'a> Hash<'a> {
	pub fn check<S: AsRef<str>>(&self, password: S) -> bool {
		let password = password.as_ref();
		match self {
			Hash::MD5(hash) => constant_time_eq(&md5::md5_apr1_encode(password, &hash.salt), &hash.hash),
			Hash::BCrypt(hash) => bcrypt::verify(password, hash).unwrap_or(false),
			Hash::SHA1(hash) => constant_time_eq(&BASE64_STANDARD.encode(Sha1::digest(password)), hash),
			Hash::Crypt(hash) => pwhash::unix_crypt::verify(password, hash),
		}
	}

	/// Parses the hash part of the htpasswd entry.
	pub fn parse(hash: &'a str) -> Option<Hash<'a>> {
		if hash.starts_with(APR1_ID) {
			let rest = hash.strip_prefix(APR1_ID)?;
			let (salt, digest) = rest.split_once('$')?;
			if salt.is_empty() || salt.len() > 8 || digest.is_empty() {
				return None;
			}
			Some(Hash::MD5(MD5Hash {
				salt: Cow::Borrowed(salt),
				hash: Cow::Borrowed(digest),
			}))
		} else if BCRYPT_IDS.iter().any(|id| hash.starts_with(id)) {
			bcrypt::HashParts::from_str(hash)
				.ok()
				.filter(|parts| parts.get_cost() <= MAX_BCRYPT_COST)
				.map(|_| Hash::BCrypt(Cow::Borrowed(hash)))
		} else if hash.starts_with("{SHA}") {
			Some(Hash::SHA1(Cow::Borrowed(&hash[SHA1_ID.len()..])))
		} else {
			// Ignore plaintext, assume crypt
			Some(Hash::Crypt(Cow::Borrowed(hash)))
		}
	}

	fn to_owned(&'a self) -> Hash<'static> {
		match self {
			Hash::MD5(MD5Hash { salt, hash }) => Hash::MD5(MD5Hash {
				salt: Cow::Owned(salt.to_string()),
				hash: Cow::Owned(hash.to_string()),
			}),
			Hash::BCrypt(hash) => Hash::BCrypt(Cow::Owned(hash.to_string())),
			Hash::SHA1(hash) => Hash::SHA1(Cow::Owned(hash.to_string())),
			Hash::Crypt(hash) => {
				let hash = hash.to_string();
				Hash::Crypt(Cow::Owned(hash))
			},
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	static DATA: &str = "user2:$apr1$7/CTEZag$omWmIgXPJYoxB3joyuq4S/
user:$apr1$lZL6V/ci$eIMz/iKDkbtys/uU7LEK00
longpassword:$apr1$5jJtzRYw$xQlupJ3AHTXrqQiCyLBwY1
bcrypt_test:$2y$05$nC6nErr9XZJuMJ57WyCob.EuZEjylDt2KaHfbfOtyb.EgL1I2jCVa
sha1_test:{SHA}W6ph5Mm5Pz8GgiULbPgzG37mj9g=
crypt_test:bGVh02xkuGli2";

	#[test]
	fn unix_crypt_verify_htpasswd() {
		let htpasswd = Htpasswd::new(DATA);
		assert!(htpasswd.check("crypt_test", "password"));
	}

	#[test]
	fn sha1_verify_htpasswd() {
		let htpasswd = Htpasswd::new(DATA);
		assert!(htpasswd.check("sha1_test", "password"));
		assert!(!htpasswd.check("sha1_test", "passwort"));
		assert!(!htpasswd.check("sha1_test", ""));
	}

	#[test]
	fn bcrypt_verify_htpasswd() {
		let htpasswd = Htpasswd::new(DATA);
		assert!(htpasswd.check("bcrypt_test", "password"));
	}

	#[test]
	fn bcrypt_verify_non_2y_prefixes() {
		let htpasswd = Htpasswd::new(
			"bcrypt_2a:$2a$04$UuTkLRZZ6QofpDOlMz32MuuxEHA43WOemOYHPz6.SjsVsyO1tDU96\n\
			 bcrypt_2b:$2b$04$EGdrhbKUv8Oc9vGiXX0HQOxSg445d458Muh7DAHskb6QbtCvdxcie",
		);
		assert!(htpasswd.check("bcrypt_2a", "password"));
		assert!(htpasswd.check("bcrypt_2b", "correctbatteryhorsestapler"));
	}

	#[test]
	fn md5_verify_htpasswd() {
		let htpasswd = Htpasswd::new(DATA);
		assert!(htpasswd.check("user", "password"));
		assert!(!htpasswd.check("user", "passwort"));
		assert!(htpasswd.check("user2", "zaq1@WSX"));
		assert!(!htpasswd.check("user2", "ZAQ1@WSX"));
		assert!(htpasswd.check("longpassword", "password-longer-than-16-chars"));
		assert!(!htpasswd.check("longpassword", "passwort-longer-than-16-chars"));
	}

	#[test]
	fn md5_apr1() {
		assert_eq!(
			md5::format_hash(
				md5::md5_apr1_encode("password", "xxxxxxxx").as_str(),
				"xxxxxxxx",
			),
			"$apr1$xxxxxxxx$dxHfLAsjHkDRmG83UXe8K0".to_string()
		);
	}

	#[test]
	fn md5_apr1_password_longer_than_digest() {
		assert_eq!(
			md5::format_hash(
				md5::md5_apr1_encode("12345678901234567", "xxxxxxxx").as_str(),
				"xxxxxxxx",
			),
			"$apr1$xxxxxxxx$e9cFJu9y.UyLugYQA0cNc1".to_string()
		);
	}

	#[test]
	fn apr1() {
		assert!(md5::verify_apr1_hash("$apr1$xxxxxxxx$dxHfLAsjHkDRmG83UXe8K0", "password").unwrap());
	}

	#[test]
	fn malformed_apr1_verify_returns_error() {
		assert!(md5::verify_apr1_hash("$apr1$", "password").is_err());
	}

	#[test]
	fn user_not_found() {
		let htpasswd = Htpasswd::new(DATA);
		assert!(!htpasswd.check("user_does_not_exist", "password"));
	}

	#[test]
	fn malformed_apr1_entry_is_ignored() {
		let htpasswd = Htpasswd::new("broken:$apr1$\nuser:$apr1$lZL6V/ci$eIMz/iKDkbtys/uU7LEK00");
		assert!(!htpasswd.check("broken", "password"));
		assert!(htpasswd.check("user", "password"));
	}

	#[test]
	fn malformed_bcrypt_entry_is_ignored() {
		let htpasswd = Htpasswd::new(
			"broken:$2y$05$short\nexpensive:$2y$31$nC6nErr9XZJuMJ57WyCob.EuZEjylDt2KaHfbfOtyb.EgL1I2jCVa\nbcrypt_test:$2y$05$nC6nErr9XZJuMJ57WyCob.EuZEjylDt2KaHfbfOtyb.EgL1I2jCVa",
		);
		assert!(!htpasswd.check("broken", "password"));
		assert!(!htpasswd.0.contains_key("expensive"));
		assert!(htpasswd.check("bcrypt_test", "password"));
	}

	#[test]
	fn crlf_and_trailing_whitespace() {
		let htpasswd = Htpasswd::new(&DATA.replace('\n', " \t\r\n"));
		assert!(htpasswd.check("user", "password"));
		assert!(htpasswd.check("bcrypt_test", "password"));
		assert!(htpasswd.check("sha1_test", "password"));
		assert!(htpasswd.check("crypt_test", "password"));
	}

	#[test]
	fn first_line_decides_duplicate_user() {
		let htpasswd = Htpasswd::new(
			"user:$apr1$lZL6V/ci$eIMz/iKDkbtys/uU7LEK00\n\
			 user:$apr1$7/CTEZag$omWmIgXPJYoxB3joyuq4S/\n\
			 dave:$2y$15$nC6nErr9XZJuMJ57WyCob.EuZEjylDt2KaHfbfOtyb.EgL1I2jCVa\n\
			 dave:$apr1$lZL6V/ci$eIMz/iKDkbtys/uU7LEK00",
		);
		assert!(htpasswd.check("user", "password"));
		assert!(!htpasswd.check("user", "zaq1@WSX"));
		assert!(!htpasswd.check("dave", "password"));
	}

	#[test]
	fn comment_lines_are_ignored() {
		let htpasswd = Htpasswd::new(
			"#user:$apr1$lZL6V/ci$eIMz/iKDkbtys/uU7LEK00\n\
			 # user2:$apr1$7/CTEZag$omWmIgXPJYoxB3joyuq4S/\n\
			 \t#crypt_test:bGVh02xkuGli2\n\
			 sha1_test:{SHA}W6ph5Mm5Pz8GgiULbPgzG37mj9g=",
		);
		assert!(!htpasswd.check("#user", "password"));
		assert!(!htpasswd.check("# user2", "zaq1@WSX"));
		assert!(!htpasswd.check("\t#crypt_test", "password"));
		assert_eq!(htpasswd.0.len(), 1);
		assert!(htpasswd.check("sha1_test", "password"));
	}
}
