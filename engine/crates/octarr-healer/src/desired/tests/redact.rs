//! Masking credentials in app objects.

use super::*;
use crate::diagnose::REDACTED;

const SECRET: &str = "s3cr3t-value-9f2c";

fn sanitized(node: Node) -> Node {
	Sanitized::new(node).node().clone()
}

fn assert_clean(node: &Sanitized) {
	let shown = format!("{node} {node:?}");
	assert!(!shown.contains(SECRET), "a credential survived: {shown}");
}

fn top(clean: &Sanitized) -> &BTreeMap<String, Node> {
	match clean.node() {
		Node::Map(fields) => fields,
		other => panic!("still an object: {other:?}"),
	}
}

#[test]
fn credential_keys_are_matched_without_regard_to_case_or_separators() {
	let secret_keys = [
		"apiKey",
		"APIKEY",
		"api_key",
		"X-Api-Key",
		"password",
		"Password",
		"passwd",
		"passkey",
		"rssPasskey",
		"token",
		"accessToken",
		"refresh_token",
		"secret",
		"clientSecret",
		"webhookSecret",
		"cookie",
		"Cookie",
		"Set-Cookie",
		"authorization",
		"Proxy-Authorization",
		"auth",
		"AUTH_HEADER",
		"pass",
		"pwd",
		"privateKey",
		"sessionId",
		"credentials",
		"passphrase",
		"signature",
		"sid",
		"rssKey",
		"username",
		"proxy_username",
		"user_name",
		"web_ui_login",
	];
	for key in secret_keys {
		assert!(is_secret_key(key), "{key} is a credential");
	}
	let plain_keys = [
		"name",
		"enable",
		"baseUrl",
		"priority",
		"authenticationMethod",
		"bypassIfHighestQuality",
		"tags",
		"key",
		"value",
		"minimumSeeders",
		"monitored",
		"id",
	];
	for key in plain_keys {
		assert!(!is_secret_key(key), "{key} is not a credential");
	}
}

#[test]
fn credentials_are_masked_at_any_depth() {
	let node = map(&[
		("name", node_text("Example Indexer")),
		("apiKey", node_text(SECRET)),
		(
			"settings",
			map(&[
				("Password", node_text(SECRET)),
				("nested", map(&[("refresh_token", node_text(SECRET))])),
				(
					"list",
					Node::List(vec![map(&[("cookie", node_text(SECRET))])]),
				),
				(
					"secrets",
					Node::List(vec![node_text(SECRET), node_text(SECRET)]),
				),
				("enabled", Node::Bool(true)),
			]),
		),
	]);

	let clean = Sanitized::new(node);

	assert_clean(&clean);
	assert_eq!(top(&clean)["apiKey"], Node::Redacted);
	assert_eq!(top(&clean)["name"], node_text("Example Indexer"));
	assert_eq!(
		clean.masked_paths(),
		[
			"apiKey",
			"settings.Password",
			"settings.list[0].cookie",
			"settings.nested.refresh_token",
			"settings.secrets",
		]
	);
}

#[test]
fn name_and_value_pairs_are_masked_by_their_name() {
	let node = map(&[
		(
			"fields",
			Node::List(vec![
				map(&[
					("name", node_text("baseUrl")),
					("value", node_text("https://indexer.example")),
				]),
				map(&[("name", node_text("apiKey")), ("value", node_text(SECRET))]),
				map(&[("name", node_text("passkey")), ("value", node_text(SECRET))]),
				map(&[
					("name", node_text("minimumSeeders")),
					("value", Node::Int(1)),
				]),
			]),
		),
		(
			"headers",
			Node::List(vec![
				map(&[
					("key", node_text("Authorization")),
					("value", node_text(&format!("Bearer {SECRET}"))),
				]),
				map(&[
					("key", node_text("Accept")),
					("value", node_text("application/json")),
				]),
			]),
		),
	]);

	let clean = Sanitized::new(node);

	assert_clean(&clean);
	assert_eq!(
		clean.masked_paths(),
		[
			"fields[name=apiKey].value",
			"fields[name=passkey].value",
			"headers[0].value",
		]
	);
	assert!(clean.to_string().contains("https://indexer.example"));
	assert!(clean.to_string().contains("application/json"));
}

#[test]
fn a_webhook_url_in_a_field_list_keeps_only_its_host() {
	let node = map(&[(
		"fields",
		Node::List(vec![
			map(&[
				("name", node_text("webhookUrl")),
				(
					"value",
					node_text(&format!("https://chat.example/hooks/77/{SECRET}")),
				),
			]),
			map(&[
				("name", node_text("headers")),
				("value", node_text(&format!("X-Relay: {SECRET}"))),
			]),
		]),
	)]);

	let clean = Sanitized::new(node);

	assert_clean(&clean);
	let shown = clean.to_string();
	assert!(shown.contains("https://chat.example/[redacted]"), "{shown}");
	assert_eq!(
		clean.masked_paths(),
		[
			"fields[name=webhookUrl].value",
			"fields[name=headers].value"
		]
	);
}

#[test]
fn credentials_inside_text_are_masked() {
	let cases = [
		(
			format!("https://user:{SECRET}@indexer.example/api"),
			"https://[redacted]@indexer.example/api".to_owned(),
		),
		(
			format!("https://{SECRET}@indexer.example/rss"),
			"https://[redacted]@indexer.example/rss".to_owned(),
		),
		(
			format!("https://indexer.example/rss?passkey={SECRET}&cat=5"),
			"https://indexer.example/rss?passkey=[redacted]&cat=5".to_owned(),
		),
		(
			format!("http://host.example:9696/1/api?t=search&apikey={SECRET}#top"),
			// A credential is masked to the end of its value, fragment and all
			"http://host.example:9696/1/api?t=search&apikey=[redacted]".to_owned(),
		),
		(format!("Bearer {SECRET}"), "Bearer [redacted]".to_owned()),
		(
			format!("MediaBrowser Token=\"{SECRET}\""),
			"MediaBrowser Token=\"[redacted]\"".to_owned(),
		),
		(
			format!("password: '{SECRET}' and more"),
			"password: '[redacted]' and more".to_owned(),
		),
		(
			"plain text: nothing=here".to_owned(),
			"plain text: nothing=here".to_owned(),
		),
	];
	for (input, expected) in cases {
		assert_eq!(sanitize_text(&input, false), expected, "{input}");
		assert_eq!(sanitized(node_text(&input)), node_text(&expected));
	}
}

#[test]
fn a_quote_in_the_user_info_does_not_end_the_url_before_its_host() {
	let cases = [
		(
			"https://alice:ab'cd@example.test/".to_owned(),
			"https://[redacted]@example.test/".to_owned(),
		),
		(
			"'https://alice:secret@example.test/'".to_owned(),
			"'https://[redacted]@example.test/'".to_owned(),
		),
		(
			format!("see 'https://alice:{SECRET}@example.test/path?x=1' for it"),
			"see 'https://[redacted]@example.test/path?x=1' for it".to_owned(),
		),
		(
			"see 'https://example.test/path' and 'mail@example.test'".to_owned(),
			"see 'https://example.test/path' and 'mail@example.test'".to_owned(),
		),
	];
	for (input, expected) in cases {
		let masked = sanitize_text(&input, false);

		assert_eq!(masked, expected, "{input}");
		assert!(!masked.contains("alice"), "{masked}");
	}
}

#[test]
fn percent_encoded_query_names_are_decoded_before_they_are_judged() {
	for name in [
		"%61pikey",
		"%41PI%4bEY",
		"pass%6Bey",
		"to%6ben",
		"api%5Fkey",
	] {
		let url = format!("https://indexer.example/rss?{name}={SECRET}&cat=2");
		let masked = sanitize_text(&url, false);
		assert!(!masked.contains(SECRET), "{name}: {masked}");
		assert!(masked.contains("cat=2"), "{masked}");
	}
}

#[test]
fn embedded_json_is_masked_by_member() {
	let json = format!(
		r#"{{"site":"indexer.example","passkey":"{SECRET}","auth":{{"user":"u","pwd":"{SECRET}"}},"n":3,"cookie":["{SECRET}"]}}"#
	);

	let masked = sanitize_text(&json, false);

	assert!(!masked.contains(SECRET), "{masked}");
	assert!(masked.contains(r#""site":"indexer.example""#), "{masked}");
	assert!(masked.contains(r#""passkey":"[redacted]""#), "{masked}");
	assert!(masked.contains(r#""n":3"#), "{masked}");

	let node = map(&[("settingsJson", node_text(&json))]);
	assert_clean(&Sanitized::new(node));
}

#[test]
fn folded_authorization_headers_are_masked_to_their_last_line() {
	let headers = format!(
		"Accept: text/plain\r\nAuthorization: Basic {SECRET}\r\n \t{SECRET}-continued\r\nX-Trace: 42"
	);

	let masked = sanitize_text(&headers, false);

	assert!(!masked.contains(SECRET), "{masked}");
	assert_eq!(
		masked,
		"Accept: text/plain\r\nAuthorization: [redacted]\r\nX-Trace: 42"
	);

	let unix = format!("Cookie: a={SECRET};\n b={SECRET}\nHost: indexer.example");
	assert_eq!(
		sanitize_text(&unix, false),
		"Cookie: [redacted]\nHost: indexer.example"
	);
}

#[test]
fn opaque_header_fields_are_masked_whole() {
	let node = map(&[
		("customHeaders", node_text(&format!("X-Relay {SECRET}"))),
		("headerCount", Node::Int(2)),
		("extraHeaders", node_text("")),
	]);

	let clean = Sanitized::new(node);

	assert_clean(&clean);
	assert_eq!(top(&clean)["customHeaders"], Node::Redacted);
	assert_eq!(top(&clean)["headerCount"], Node::Int(2));
	assert_eq!(top(&clean)["extraHeaders"], node_text(""));
}

#[test]
fn a_webhook_url_keeps_only_its_host() {
	let node = map(&[
		(
			"webhookUrl",
			node_text(&format!("https://chat.example/api/hooks/123/{SECRET}")),
		),
		("url", node_text("https://octarr.example/hooks/sonarr")),
	]);

	let clean = Sanitized::new(node);

	assert_clean(&clean);
	assert_eq!(
		top(&clean)["webhookUrl"],
		node_text("https://chat.example/[redacted]")
	);
	assert_eq!(
		top(&clean)["url"],
		node_text("https://octarr.example/hooks/sonarr")
	);
}

#[test]
fn app_masks_and_empty_credentials_are_kept_apart() {
	let node = map(&[
		("apiKey", node_text("********")),
		("password", node_text("")),
		("token", Node::Null),
		("note", node_text("****")),
		("stars", node_text("**")),
	]);

	let clean = Sanitized::new(node);

	assert_eq!(top(&clean)["apiKey"], Node::Redacted);
	assert_eq!(top(&clean)["password"], node_text(""));
	assert_eq!(top(&clean)["token"], Node::Null);
	assert_eq!(top(&clean)["note"], Node::Redacted);
	assert_eq!(top(&clean)["stars"], node_text("**"));
	assert_eq!(Node::Redacted.to_string(), crate::diagnose::REDACTED);
}

#[test]
fn masking_twice_changes_nothing() {
	let node = map(&[
		("apiKey", node_text(SECRET)),
		(
			"url",
			node_text(&format!("https://u:{SECRET}@h.example/?token={SECRET}")),
		),
		(
			"blob",
			node_text(&format!(r#"{{"passkey":"{SECRET}","x":[1,2]}}"#)),
		),
		(
			"header",
			node_text(&format!("Authorization: Basic {SECRET}\n more")),
		),
	]);
	let once = Sanitized::new(node);
	let twice = Sanitized::new(once.node().clone());
	assert_eq!(once, twice);
	assert_clean(&once);
}

#[test]
fn embedded_json_with_values_on_their_own_lines_is_masked() {
	let json = format!(
		"{{\n  \"site\": \"indexer.example\",\n  \"passkey\":\n    \"{SECRET}\",\n  \"auth\": {{\n    \"pwd\"\n      :\n      \"{SECRET}\"\n  }},\n  \"ratio\": 1.50\n}}"
	);

	let masked = sanitize_text(&json, false);

	assert!(!masked.contains(SECRET), "{masked}");
	assert_eq!(
		masked,
		r#"{"site":"indexer.example","passkey":"[redacted]","auth":"[redacted]","ratio":1.50}"#
	);
}

#[test]
fn escaped_member_names_are_decoded_before_they_are_judged() {
	let escaped = [
		["\\", "u0070asskey"].concat(),
		["\\", "u0061pi", "\\", "u004bey"].concat(),
		["to", "\\", "u006Ben"].concat(),
		["pass", "\\", "u0077ord"].concat(),
		// A surrogate pair before the name still decodes
		["\\", "ud83d", "\\", "ude00", "passkey"].concat(),
	];
	for name in escaped {
		assert!(name.contains('\\'), "{name}");
		let json = format!(r#"{{"{name}":"{SECRET}","n":2}}"#);

		let masked = sanitize_text(&json, false);

		assert!(!masked.contains(SECRET), "{name}: {masked}");
		assert!(masked.contains(r#""n":2"#), "{masked}");
	}
}

#[test]
fn embedded_json_is_masked_by_the_rules_for_objects() {
	let json = format!(
		r#"{{"webhookUrl":"https://chat.example/hooks/{SECRET}","fields":[{{"name":"webhookUrl","value":"https://chat.example/x/{SECRET}"}},{{"name":"apiKey","value":"{SECRET}"}},{{"name":"label","value":"kept"}}],"headers":"X-Relay: {SECRET}","nested":"{{\"token\":\"{SECRET}\"}}"}}"#
	);

	let masked = sanitize_text(&json, false);

	assert!(!masked.contains(SECRET), "{masked}");
	assert!(
		masked.contains(r#""webhookUrl":"https://chat.example/[redacted]""#),
		"{masked}"
	);
	assert!(
		masked.contains(r#"{"name":"webhookUrl","value":"https://chat.example/[redacted]"}"#),
		"{masked}"
	);
	assert!(
		masked.contains(r#"{"name":"apiKey","value":"[redacted]"}"#),
		"{masked}"
	);
	assert!(
		masked.contains(r#"{"name":"label","value":"kept"}"#),
		"{masked}"
	);
	assert!(masked.contains(r#""headers":"[redacted]""#), "{masked}");
	assert_eq!(sanitize_text(&masked, false), masked);

	let node = map(&[("settings", node_text(&json))]);
	assert_clean(&Sanitized::new(node));
}

#[test]
fn text_not_shaped_as_json_is_still_scanned() {
	for text in [
		format!(r#"{{"passkey":"{SECRET}","#),
		format!("note {{not json, token={SECRET}"),
		format!("Authorization: Bearer {SECRET}"),
	] {
		let masked = sanitize_text(&text, false);
		assert!(!masked.contains(SECRET), "{masked}");
		assert_ne!(masked, REDACTED, "prose is scanned, not masked whole");
	}
	assert_eq!(sanitize_text("note {not json", false), "note {not json");
	assert_eq!(
		sanitize_text(&format!("Authorization: Bearer {SECRET}"), false),
		"Authorization: [redacted]"
	);
}

#[test]
fn repeated_member_names_mask_the_whole_object() {
	let json = format!(
		r#"{{"site":"a.example","pair":{{"name":"apiKey","value":"{SECRET}","name":"label"}}}}"#
	);

	let masked = sanitize_text(&json, false);

	assert!(!masked.contains(SECRET), "{masked}");
	assert_eq!(masked, r#"{"site":"a.example","pair":"[redacted]"}"#);

	// At the top, the whole text goes
	let json = format!(r#"{{"name":"apiKey","value":"{SECRET}","name":"label"}}"#);
	assert_eq!(sanitize_text(&json, false), REDACTED);
	let node = map(&[("settings", node_text(&json))]);
	assert_eq!(sanitized(node), map(&[("settings", Node::Redacted)]));
}

#[test]
fn json_nested_past_the_budget_is_masked_whole_rather_than_scanned() {
	// A pair the text scanner cannot read: only the parse knows `value` is a credential
	let pair = format!(r#"{{"name":"apiKey","value":"{SECRET}"}}"#);
	let deep = format!("{}{pair}{}", "[".repeat(70), "]".repeat(70));
	assert_eq!(sanitize_text(&deep, false), REDACTED);

	// The budget is shared: objects around the text count against the JSON inside it
	let inner = format!("{}{pair}{}", "[".repeat(40), "]".repeat(40));
	let mut node = map(&[("settings", node_text(&inner))]);
	for _ in 0..30 {
		node = map(&[("child", node)]);
	}
	let shown = Sanitized::new(node).to_string();
	assert!(!shown.contains(SECRET), "{shown}");
	assert!(
		!shown.contains("apiKey"),
		"the JSON was masked whole: {shown}"
	);

	// Within the budget it is read as usual
	let shallow = format!("{}{pair}{}", "[".repeat(10), "]".repeat(10));
	let masked = sanitize_text(&shallow, false);
	assert!(
		masked.contains(r#""name":"apiKey","value":"[redacted]""#),
		"{masked}"
	);
}

#[test]
fn json_with_leading_zeros_or_signed_escapes_is_not_json() {
	// Shaped as JSON and not strict JSON: masked whole, never scanned
	let backslash = "\\";
	for text in [
		r#"{"n": 01}"#.to_owned(),
		r#"{"n": -01}"#.to_owned(),
		format!(r#"{{"x{backslash}u+041": 1}}"#),
		format!(r#"{{"x{backslash}u-041": 1}}"#),
		format!(r"{{'passkey': '{SECRET}'}}"),
		r"[1, 2,]".to_owned(),
		// A whole value with text after it
		format!(r#"{{"passkey":"{SECRET}"}} trailing"#),
	] {
		assert_eq!(sanitize_text(&text, false), REDACTED, "{text}");
	}
	// Valid numbers still are
	assert_eq!(
		sanitize_text(r#"{"n": 0, "m": -0.5, "k": 10}"#, false),
		r#"{"n":0,"m":-0.5,"k":10}"#
	);
}

#[test]
fn malformed_json_never_falls_back_to_the_scanner() {
	// A pair only the parse can read, behind a syntax error the scanner would step past
	let text = format!(r#"{{"n":01,"pair":{{"name":"apiKey","value":"{SECRET}"}}}}"#);

	assert_eq!(sanitize_text(&text, false), REDACTED);

	let node = map(&[("settings", node_text(&text))]);
	assert_eq!(sanitized(node), map(&[("settings", Node::Redacted)]));
	let array = format!(r#"  [{{"name":"apiKey","value":"{SECRET}"}}, 01]  "#);
	assert_eq!(sanitize_text(&array, false), REDACTED);
}

#[test]
fn json_nested_past_the_budget_is_masked_whole_even_unclosed() {
	let pair = format!(r#"{{"name":"apiKey","value":"{SECRET}"}}"#);
	let text = format!("{}{pair}", "[".repeat(65));

	assert_eq!(sanitize_text(&text, false), REDACTED);

	// Opened, never closed and within the budget, it reads as prose and is scanned
	let shallow = format!("[[ token={SECRET}");
	let masked = sanitize_text(&shallow, false);
	assert!(!masked.contains(SECRET), "{masked}");
	assert_ne!(masked, REDACTED);
}
