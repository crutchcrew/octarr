use proptest::prelude::*;

use super::*;

/// Secrets as a configuration would hold them: an arr API key, a client password with symbols
/// in it, an ntfy token and a VPN key.
const SECRETS: [&str; 4] = [
	"0123456789abcdef0123456789abcdef",
	"p@ss w0rd/with&symbols",
	"tk_examplentfytokenvalue0001",
	"WgPrivKey+base64/value=",
];

/// `value` with every byte percent-encoded, in lowercase hex.
fn encode_all(value: &str) -> String {
	value
		.bytes()
		.map(|byte| format!("%{byte:02x}"))
		.collect::<Vec<_>>()
		.concat()
}

#[test]
fn replaces_every_configured_secret_as_it_is_and_percent_encoded() {
	let redactor = Redactor::new(SECRETS);
	let text = format!(
		"failed with key {} and password {}; retried as ?p={}",
		SECRETS[0], SECRETS[1], "p%40ss%20w0rd%2Fwith%26symbols"
	);

	let scrubbed = redactor.scrub(&text);

	assert!(!redactor.leaks(&scrubbed), "{scrubbed}");
	assert!(!scrubbed.contains("w0rd"), "{scrubbed}");
	assert!(
		scrubbed.starts_with("failed with key [redacted]"),
		"{scrubbed}"
	);
}

#[test]
fn finds_a_secret_in_any_case_and_any_encoding() {
	let secret = "Hunter2-Pass";
	let redactor = Redactor::new([secret]);
	let forms = [
		"HUNTER2-PASS".to_owned(),
		"hunter2-pass".to_owned(),
		encode_all(secret),
		encode_all(secret).to_uppercase(),
		encode_all(&encode_all(secret)),
		encode_all(&encode_all(&encode_all(secret))),
		"Hunter2%2dPass".to_owned(),
	];

	let scrubbed = forms
		.clone()
		.map(|form| redactor.scrub(&format!("x {form} y")));

	for (form, text) in forms.iter().zip(&scrubbed) {
		assert_eq!(text, "x [redacted] y", "{form}");
	}
}

#[test]
fn finds_short_secrets_and_ones_inside_the_mask() {
	let redactor = Redactor::new(["ab", "dact", "longer-secret"]);

	let scrubbed = redactor.scrub("tab redaction longer-secret");

	let outside_masks = scrubbed.replace(MASK, "|");

	assert_eq!(scrubbed, "t[redacted] re[redacted]ion [redacted]");
	assert!(!outside_masks.contains("ab"), "{scrubbed}");
	assert!(!outside_masks.contains("dact"), "{scrubbed}");
	assert!(!redactor.leaks(&scrubbed), "{scrubbed}");
	assert!(redactor.is_clean(&scrubbed), "{scrubbed}");
}

#[test]
fn leaves_no_piece_of_secrets_that_overlap() {
	let redactor = Redactor::new(["abcdef", "defghi", "cdefgh"]);

	let scrubbed = redactor.scrub("<abcdefghi>");

	assert_eq!(scrubbed, "<[redacted]>");
}

#[test]
fn withholds_the_whole_text_when_a_secret_could_form_again() {
	let redactor = Redactor::new(["]abab"]);

	let scrubbed = redactor.scrub("x]abababab");

	assert!(!redactor.leaks(&scrubbed), "{scrubbed}");
}

#[test]
fn masks_credentials_that_were_never_configured() {
	let redactor = Redactor::default();
	let cases = [
		(
			"Authorization: Bearer abc.def-ghi",
			"Authorization: [redacted]",
		),
		(
			"request had authorization:Basic dXNlcjpwYXNz\nnext line",
			"request had authorization:[redacted]\nnext line",
		),
		("X-Api-Key: 5f2a", "X-Api-Key: [redacted]"),
		(
			"sent bearer eyJhbGciOi.x.y today",
			"sent bearer [redacted] today",
		),
		(
			"https://example.net/api?passkey=s3cr3t&info=1",
			"https://example.net/api?passkey=[redacted]&info=1",
		),
		(
			"http://admin:hunter2@192.0.2.1:8080/api",
			"http://[redacted]@192.0.2.1:8080/api",
		),
		(
			r#"{"api_key":"abc123","name":"x"}"#,
			r#"{"api_key":"[redacted]","name":"x"}"#,
		),
		(
			"password = hunter2, user = bob",
			"password = [redacted], user = bob",
		),
		("token oct_0011223344556677_Zm9vYmFy", "token [redacted]"),
		("ntfy said tk_abcdefghijklmnop", "ntfy said [redacted]"),
		("Cookie: octarr_session=abc", "Cookie: [redacted]"),
	];

	let scrubbed: Vec<String> = cases.iter().map(|(text, _)| redactor.scrub(text)).collect();

	for ((_, expected), got) in cases.iter().zip(&scrubbed) {
		assert_eq!(got, expected);
	}
}

#[test]
fn masks_credentials_in_their_serialized_forms() {
	let redactor = Redactor::default();
	let cases = [
		// A header folded over lines
		(
			"Authorization: Bearer\n\tabcdefghij\n  klmnop\nHost: x",
			"Authorization: [redacted]\nHost: x",
		),
		("Cookie: a=1;\r\n b=2\r\nnext", "Cookie: [redacted]\r\nnext"),
		// Headers as JSON keys
		(
			r#"{"headers":{"Cookie":"sid=abc; other=1","Authorization":"Basic Zm9vOmJhcg=="}}"#,
			r#"{"headers":{"Cookie":"[redacted]","Authorization":"[redacted]"}}"#,
		),
		(r#"{"X-Api-Key": "abcd"}"#, r#"{"X-Api-Key": "[redacted]"}"#),
		// Basic, however short or plain it looks
		(
			"used Basic YTpi to sign in",
			"used Basic [redacted] to sign in",
		),
		("used basic dXNlcjpwYXNz", "used basic [redacted]"),
		// Names written percent-encoded
		("/x?pass%6Bey=abc&y=1", "/x?pass%6Bey=[redacted]&y=1"),
		("/x?api%255Fkey=abc", "/x?api%255Fkey=[redacted]"),
		("sonarr_api_key=abcd", "sonarr_api_key=[redacted]"),
		// Trackers: scheme, host and port only
		(
			"https://tracker.example/announce?passkey=s3cr3t&info=1",
			"https://tracker.example/[redacted]",
		),
		(
			"see https://tracker.example:8443/abc/announce.php for it",
			"see https://tracker.example:8443/[redacted] for it",
		),
		(
			"udp://tracker.example:1337/x/scrape",
			"udp://tracker.example:1337/[redacted]",
		),
		(
			"http://tracker.example/%61nnounce?k=v",
			"http://tracker.example/[redacted]",
		),
	];

	let scrubbed: Vec<String> = cases.iter().map(|(text, _)| redactor.scrub(text)).collect();

	for ((text, expected), got) in cases.iter().zip(&scrubbed) {
		assert_eq!(got, expected, "{text}");
	}
}

#[test]
fn leaves_ordinary_text_alone() {
	let redactor = Redactor::new(SECRETS);
	let texts = [
		"Show.Name.S01E02.1080p.WEB-DL.x264-GROUP stalled for 3 days",
		"The monkey=3 basic settings token bucket stays",
		"Import blocked: episode 4 is not in the pack",
		"https://octarr.example/healer/incidents/4",
	];

	let scrubbed = texts.map(|text| redactor.scrub(text));

	assert_eq!(scrubbed, texts);
}

#[test]
fn prints_how_many_secrets_it_holds_and_none_of_them() {
	let redactor = Redactor::new(SECRETS);

	let printed = format!("{redactor:?}");

	assert!(
		SECRETS.iter().all(|secret| !printed.contains(secret)),
		"{printed}"
	);
}

proptest! {
	#[test]
	fn no_configured_secret_survives_whatever_surrounds_it(
		secret in "[ -~]{1,40}",
		before in "[ -~]{0,40}",
		after in "[ -~]{0,40}",
		times in 1_usize..4,
	) {
		let redactor = Redactor::new([secret.as_str()]);
		let text = format!("{before}{}{after}", secret.repeat(times));

		let scrubbed = redactor.scrub(&text);

		prop_assert!(!redactor.leaks(&scrubbed));
		prop_assert!(redactor.is_clean(&scrubbed));
	}

	#[test]
	fn no_secret_survives_in_any_case_or_encoding(
		secret in "[A-Za-z0-9!@#$&*+/=._-]{6,30}",
		rounds in 0_usize..=3,
		upper in any::<bool>(),
		before in "[a-z ]{0,20}",
	) {
		let redactor = Redactor::new([secret.as_str()]);
		let mut form = if upper { secret.to_uppercase() } else { secret.to_lowercase() };

		for _ in 0..rounds {
			form = encode_all(&form);
		}

		let scrubbed = redactor.scrub(&format!("{before}{form}"));

		prop_assert!(!redactor.leaks(&scrubbed));
		prop_assert!(!scrubbed.replace(MASK, "|").to_lowercase().contains(&secret.to_lowercase()));
	}

	#[test]
	fn overlapping_secrets_leave_no_piece(
		text in "[a-f]{12,40}",
		cuts in prop::collection::vec((0_usize..40, 3_usize..10), 2..5),
	) {
		let secrets: Vec<String> = cuts
			.iter()
			.filter_map(|(start, len)| text.get(*start..(*start + *len).min(text.len())))
			.filter(|piece| piece.len() >= 3)
			.map(str::to_owned)
			.collect();
		let redactor = Redactor::new(secrets.iter().map(String::as_str));

		let scrubbed = redactor.scrub(&text);

		let outside_masks = scrubbed.replace(MASK, "|");

		for secret in &secrets {
			prop_assert!(!outside_masks.contains(secret.as_str()));
		}
	}

	#[test]
	fn no_authorization_header_value_survives(
		value in "[A-Za-z0-9+/=._-]{8,60}",
		name in prop::sample::select(vec!["Authorization", "authorization", "AUTHORIZATION"]),
		before in "[a-z ]{0,20}",
		folded in any::<bool>(),
	) {
		let text = if folded {
			format!("{before}\n{name}: Bearer\n {value}\nafter")
		} else {
			format!("{before}\n{name}: Bearer {value}\nafter")
		};

		let scrubbed = Redactor::default().scrub(&text);

		prop_assert!(!scrubbed.contains(&value));
	}

	#[test]
	fn no_passkey_in_a_tracker_url_survives(
		passkey in "[0-9A-Za-z]{8,40}",
		host in "[a-z]{3,12}",
	) {
		let texts = [
			format!("https://{host}.example/announce?passkey={passkey}"),
			format!("https://{host}.example/{passkey}/announce"),
			format!("http://{host}.example:2710/announce.php?pk={passkey}"),
		];

		let scrubbed = texts.map(|text| Redactor::default().scrub(&text));

		prop_assert!(scrubbed.iter().all(|text| !text.contains(&passkey)));
	}

	#[test]
	fn scrubbing_again_changes_nothing(text in "[ -~\n]{0,120}") {
		let redactor = Redactor::new(["hunter2", "0123456789abcdef"]);

		let once = redactor.scrub(&text);
		let twice = redactor.scrub(&once);

		prop_assert_eq!(once, twice);
	}
}

#[test]
fn replaces_a_configured_secret_in_any_letter_case_beyond_ascii() {
	let redactor = Redactor::new(["ÉtoileSecrète"]);
	let texts = [
		"value étoilesecrète here",
		"value ÉTOILESECRÈTE here",
		"value %C3%A9toileSECR%C3%88TE here",
	];

	let scrubbed = texts.map(|text| redactor.scrub(text));

	for text in &scrubbed {
		assert!(text.starts_with("value "), "{text}");
		assert!(text.ends_with(" here"), "{text}");
		assert!(redactor.is_clean(text), "{text}");
		let lower = text.to_lowercase();
		assert!(!lower.contains("toile"), "{text}");
		assert!(!lower.contains("secr"), "{text}");
	}
}

#[test]
fn replaces_a_configured_secret_that_opens_a_header_or_url_part_whole() {
	let secret = "Zq7Plain-Value";
	let redactor = Redactor::new([secret]);
	let texts = [
		format!("Cookie: {secret}=1;\r\n session=abc"),
		format!(r#"{{"Authorization": "{secret} extra-part"}}"#),
		format!("GET /api?apikey={}rest-of-it&x=1", encode_all(secret)),
		format!("http://tracker.example:6969/{secret}abcdef/announce?info_hash=1"),
	];

	let scrubbed = texts.each_ref().map(|text| redactor.scrub(text));

	for text in &scrubbed {
		let outside = text.replace(MASK, "|").to_lowercase();
		assert!(redactor.is_clean(text), "{text}");
		assert!(!outside.contains("zq7"), "{text}");
		assert!(!outside.contains("plain"), "{text}");
		assert!(!outside.contains("value"), "{text}");
		assert!(!outside.contains("extra-part"), "{text}");
		assert!(!outside.contains("rest-of-it"), "{text}");
		assert!(!outside.contains("abcdef"), "{text}");
	}
}

#[test]
fn folds_case_fully_as_unicode_does() {
	let sharp = Redactor::new(["Straße"]);
	let dotted = Redactor::new(["İstanbul"]);
	let combining = Redactor::new(["i\u{307}stanbul"]);
	let sigma = Redactor::new(["ΣΟΦΙΑΣ"]);

	let found = [
		sharp.scrub("STRASSE"),
		sharp.scrub("%53TRASSE"),
		sharp.scrub("strasse"),
		sharp.scrub("STRAẞE"),
		dotted.scrub("i\u{307}stanbul"),
		combining.scrub("İSTANBUL"),
		sigma.scrub("σοφιας"),
		sigma.scrub("σοφιασ"),
	];

	assert_eq!(found, [MASK; 8].map(str::to_owned));
}

#[test]
fn reads_past_a_mask_that_is_only_part_of_a_value() {
	let redactor = Redactor::default();
	let texts = [
		"announce at https://tracker.example/[redacted]abc123/announce now",
		"Cookie: [redacted]session=abc123\r\n next=val",
		"retry with apikey=[redacted]tail77 later",
		"sent with Bearer [redacted]Zx81kq7 ok",
	];

	let scrubbed = texts.map(|text| redactor.scrub(text));
	let again = scrubbed.each_ref().map(|text| redactor.scrub(text));

	assert_eq!(
		scrubbed,
		[
			"announce at https://tracker.example/[redacted] now",
			"Cookie: [redacted]",
			"retry with apikey=[redacted] later",
			"sent with Bearer [redacted] ok",
		]
		.map(str::to_owned)
	);
	assert_eq!(again, scrubbed);
}

#[test]
fn settles_a_spaced_or_marked_release_name_to_nothing_it_names() {
	let redactor = Redactor::default();
	let texts = [
		"Sample Film 2025 1080p WEB-DL",
		"[hidden]Sample.mkv",
		"Grabbed Sample%20Film%2Emkv",
		"Sample Show S01E02 is stuck",
	];

	let settled = texts.map(|text| settle(&redactor, text, 200));

	assert_eq!(settled, ["[hidden]"; 4].map(str::to_owned));
}

#[test]
fn folds_every_character_to_a_form_that_folds_to_itself() {
	let fold = |text: &str| crate::notify::redact::fold_bytes(text.as_bytes());
	let mut broken = Vec::new();

	for character in (0..=0x0010_ffff).filter_map(char::from_u32) {
		let folded = fold(&character.to_string());
		let upper = fold(&character.to_uppercase().to_string());
		let lower = fold(&character.to_lowercase().to_string());

		if fold(&String::from_utf8_lossy(&folded)) != folded || upper != folded || lower != folded {
			broken.push(character);
		}
	}

	assert_eq!(broken, Vec::<char>::new());
}

#[test]
fn reads_a_raw_header_through_its_folded_lines_past_a_quoted_mask() {
	let redactor = Redactor::default();
	let texts = [
		"Cookie: \"[redacted]\"\r\n next=tail77",
		"Set-Cookie: '[redacted]'\r\n\tnext=tail77",
		r#"{"Cookie": "[redacted]", "page": 2}"#,
	];

	let scrubbed = texts.map(|text| redactor.scrub(text));

	assert_eq!(
		scrubbed,
		[
			"Cookie: [redacted]",
			"Set-Cookie: [redacted]",
			r#"{"Cookie": "[redacted]", "page": 2}"#,
		]
		.map(str::to_owned)
	);
}

#[test]
fn withholds_a_text_whose_file_name_may_start_words_before() {
	let redactor = Redactor::default();
	let texts = [
		"Sample Film.mkv",
		"My Show S01.mp4",
		"Grabbed Some Movie.avi today",
	];
	let clear = ["Stuck: episode.mkv", "episode.mkv is stuck"];

	let withheld = texts.map(|text| settle(&redactor, text, 200));
	let kept = clear.map(|text| settle(&redactor, text, 200));

	assert_eq!(withheld, ["[hidden]"; 3].map(str::to_owned));
	assert_eq!(
		kept,
		["Stuck: [hidden]", "[hidden] is stuck"].map(str::to_owned)
	);
}

#[test]
fn withholds_a_text_whose_file_name_follows_a_mark_a_name_can_hold() {
	let redactor = Redactor::default();
	let texts = [
		"Sample! Film.mkv",
		"Sample (2019).mkv",
		"Sample+Film.mkv failed",
		"Sample - Film.mkv",
		"[Sample (2019).mkv]",
		"Sample+.mkv",
		"(Sample.mkv)",
		"[Sample.mp4]",
		"Got Sample/.avi, then stopped",
	];
	let clear = [
		"Stuck: episode.mkv",
		"episode.mkv is stuck",
		"Stuck\nepisode.mkv",
	];

	let withheld = texts.map(|text| settle(&redactor, text, 200));
	let kept = clear.map(|text| settle(&redactor, text, 200));

	assert_eq!(withheld, ["[hidden]"; 9].map(str::to_owned));
	assert_eq!(
		kept,
		["Stuck: [hidden]", "[hidden] is stuck", "Stuck\n[hidden]"].map(str::to_owned)
	);
}

#[test]
fn hides_a_path_whole_whatever_brackets_its_folders_hold() {
	let redactor = Redactor::default();
	let texts = [
		"Could not open /srv/media/[Private]/Show",
		"Could not open /srv/media/{Private}/Show",
		"Could not open /srv/media/(Private)/Show.",
		"Could not open /srv/media/[Private]/Show.mkv, retrying",
	];
	let names = ["[Sample (2019).mkv]", "[Sample.mp4]", "{Sample.avi}"];

	let settled = texts.map(|text| settle(&redactor, text, 200));
	let withheld = names.map(|text| settle(&redactor, text, 200));

	assert_eq!(
		settled,
		[
			"Could not open [hidden]",
			"Could not open [hidden]",
			"Could not open [hidden].",
			"Could not open [hidden], retrying",
		]
		.map(str::to_owned)
	);
	assert_eq!(withheld, ["[hidden]"; 3].map(str::to_owned));
}
