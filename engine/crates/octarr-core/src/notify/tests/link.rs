use std::fmt::Write as _;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use super::*;
use crate::config::Secret;
use crate::notify::link::{hmac, sign};

fn hex(bytes: &[u8]) -> String {
	bytes.iter().fold(String::new(), |mut text, byte| {
		let _ = write!(text, "{byte:02x}");
		text
	})
}

/// A token for the first answer of a decision `id` that destroys nothing, made at `issued_at`
/// to live `lifetime` seconds.
fn token(id: &str, issued_at: i64, lifetime: i64) -> Result<String, Box<dyn std::error::Error>> {
	let decision = decision(id, ActionClass::A1, &[Effect::Changes, Effect::Keeps])?;
	let tap = *decision
		.one_tap()
		.first()
		.ok_or("an answer a button may give")?;

	Ok(sign(
		&key()?,
		tap,
		issued_at,
		issued_at + lifetime,
		[1; NONCE_BYTES],
	)?)
}

#[test]
fn computes_hmac_sha256_as_rfc_4231_does() {
	let short_key = hmac(b"Jefe", &[b"what do ya want ", b"for nothing?"]);
	let long_key = hmac(
		&[0xaa; 131],
		&[b"Test Using Larger Than Block-Size Key - Hash Key First"],
	);

	assert_eq!(
		hex(&short_key),
		"5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
	);
	assert_eq!(
		hex(&long_key),
		"60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
	);
}

#[test]
fn verifies_a_link_it_signed_until_it_expires() -> TestResult {
	let token = token("d-1", NOW, HOUR)?;

	let tap = verify(&key()?, "d-1", &token, NOW);
	let late = verify(&key()?, "d-1", &token, NOW + HOUR);

	assert_eq!(
		tap,
		Ok(Tap {
			choice: "choice-0".to_owned(),
			nonce: [1; NONCE_BYTES],
			issued_at: NOW,
			expires_at: NOW + HOUR,
		})
	);
	assert_eq!(late, Err(TapError::Expired));
	Ok(())
}

#[test]
fn refuses_a_link_for_another_decision_key_or_with_any_byte_changed() -> TestResult {
	let token = token("d-1", NOW, HOUR)?;
	let raw = URL_SAFE_NO_PAD.decode(&token)?;
	let mut other_bytes = KEY_BYTES;
	other_bytes[0] ^= 0xff;

	let other_decision = verify(&key()?, "d-2", &token, NOW);
	let other_key = verify(&TapKey::new(other_bytes)?, "d-1", &token, NOW);
	let garbage = verify(&key()?, "d-1", "not a token", NOW);
	let short = verify(&key()?, "d-1", &token[..10], NOW);
	let changed: Vec<Result<Tap, TapError>> = (0..raw.len())
		.map(|at| {
			let mut bytes = raw.clone();
			bytes[at] ^= 0x01;
			key().map_or(Err(TapError::Forged), |key| {
				verify(&key, "d-1", &URL_SAFE_NO_PAD.encode(bytes), NOW)
			})
		})
		.collect();

	assert_eq!(other_decision, Err(TapError::Forged));
	assert_eq!(other_key, Err(TapError::Forged));
	assert_eq!(garbage, Err(TapError::Forged));
	assert_eq!(short, Err(TapError::Forged));
	assert!(changed.iter().all(Result::is_err));
	Ok(())
}

#[test]
fn refuses_a_link_while_the_clock_reads_before_its_making() -> TestResult {
	let token = token("d-1", NOW, HOUR)?;

	let slack = verify(&key()?, "d-1", &token, NOW - CLOCK_SLACK);
	let set_back = verify(&key()?, "d-1", &token, NOW - CLOCK_SLACK - 1);
	let far_back = verify(&key()?, "d-1", &token, NOW - 30 * 24 * HOUR);

	assert!(slack.is_ok());
	assert_eq!(set_back, Err(TapError::NotYetValid));
	assert_eq!(far_back, Err(TapError::NotYetValid));
	Ok(())
}

#[test]
fn signs_only_links_that_live_a_bounded_time() {
	let too_short = token("d-1", NOW, TAP_LIFETIME_MIN - 1);
	let zero = token("d-1", NOW, 0);
	let too_long = token("d-1", NOW, TAP_LIFETIME_MAX + 1);
	let longest = token("d-1", NOW, TAP_LIFETIME_MAX);

	assert!(too_short.is_err());
	assert!(zero.is_err());
	assert!(too_long.is_err());
	assert!(longest.is_ok());
}

#[test]
fn refuses_a_key_that_cannot_be_random() -> TestResult {
	let zero = TapKey::new([0; 32]);
	let same = TapKey::new([7; 32]);
	let few = TapKey::new(std::array::from_fn(|at| if at % 2 == 0 { 1 } else { 2 }));
	let generated = TapKey::generate()?;

	let printed = format!("{generated:?}");

	assert!(zero.is_err());
	assert!(same.is_err());
	assert!(few.is_err());
	assert_eq!(printed, "TapKey(***)");
	Ok(())
}

#[test]
fn derives_a_key_only_from_a_long_varied_secret_and_never_prints_it() -> TestResult {
	let short = TapKey::derive(&Secret::new("short-secret".to_owned()));
	let plain = TapKey::derive(&Secret::new("a".repeat(64)));
	let strong = TapKey::derive(&Secret::new(
		"a-long-boot-secret-with-enough-variety-0123".to_owned(),
	))?;

	let printed = format!("{strong:?}");

	assert!(short.is_err());
	assert!(plain.is_err());
	assert_eq!(printed, "TapKey(***)");
	Ok(())
}

#[test]
fn refuses_a_notifier_whose_links_would_live_too_short_or_too_long() -> TestResult {
	let lifetimes = [
		Duration::ZERO,
		Duration::from_secs(60),
		Duration::from_hours(24 * 31),
	];

	for lifetime in lifetimes {
		let mut settings = settings()?;
		settings.tap_lifetime = lifetime;

		let built = Notifier::new(Recorder::default(), settings, key()?, Redactor::default());

		assert!(built.is_err(), "{lifetime:?}");
	}

	Ok(())
}

#[test]
fn takes_only_a_plain_http_or_https_base() -> TestResult {
	let plain = BaseUrl::parse("https://octarr.example/")?;
	let nested = BaseUrl::parse("http://192.0.2.10:8080/octarr/")?;
	let refused = [
		"octarr.example",
		"ftp://octarr.example",
		"javascript:alert(1)",
		"https://user:pass@octarr.example",
		"https://octarr.example/?apikey=1",
		"https://octarr.example/#top",
		"file:///etc",
		"https://octarr.example/a//b",
	]
	.map(BaseUrl::parse);

	let printed = format!("{nested:?}");

	assert_eq!(plain.as_str(), "https://octarr.example");
	assert_eq!(nested.as_str(), "http://192.0.2.10:8080/octarr");
	assert!(refused.iter().all(Result::is_err));
	assert_eq!(printed, "BaseUrl(..)");
	Ok(())
}

#[test]
fn points_a_path_that_would_leave_the_base_at_the_home_page() -> TestResult {
	let base = BaseUrl::parse("https://octarr.example/octarr")?;

	let pages = [
		"/healer/incidents/42",
		"/healer/incidents?state=open",
		"//evil.example/",
		"https://evil.example/",
		"/../admin",
		"/%2e%2e/admin",
		"/%2E%2E/%2e%2e/admin",
		"/healer/%2e%2e/%2e%2e/admin",
		"/healer/./x",
		"/a%2fb",
		"/a%5cb",
		"/%6cogin",
		"relative",
		"/a\\b",
		"/a b",
		"/x?q=<script>",
		"/x#top",
	]
	.map(|path| base.page(path));

	assert_eq!(
		pages,
		[
			"https://octarr.example/octarr/healer/incidents/42",
			"https://octarr.example/octarr/healer/incidents?state=open",
			"https://octarr.example/octarr/",
			"https://octarr.example/octarr/",
			"https://octarr.example/octarr/",
			"https://octarr.example/octarr/",
			"https://octarr.example/octarr/",
			"https://octarr.example/octarr/",
			"https://octarr.example/octarr/",
			"https://octarr.example/octarr/",
			"https://octarr.example/octarr/",
			"https://octarr.example/octarr/",
			"https://octarr.example/octarr/",
			"https://octarr.example/octarr/",
			"https://octarr.example/octarr/",
			"https://octarr.example/octarr/",
			"https://octarr.example/octarr/",
		]
	);
	Ok(())
}

#[test]
fn points_at_the_list_for_a_decision_id_no_path_can_carry() -> TestResult {
	let base = BaseUrl::parse(BASE)?;

	let pages = ["d-1", "../x", "a/b", ""].map(|id| base.decision(id));

	assert_eq!(
		pages,
		[
			"https://octarr.example/decisions/d-1",
			"https://octarr.example/decisions",
			"https://octarr.example/decisions",
			"https://octarr.example/decisions",
		]
	);
	Ok(())
}

#[test]
fn prints_no_choice_or_nonce_of_a_verified_link() -> TestResult {
	let token = token("d-1", NOW, HOUR)?;

	let tap = verify(&key()?, "d-1", &token, NOW)?;
	let printed = format!("{tap:?}");

	assert_eq!(printed, "Tap(..)");
	Ok(())
}
