use super::{SHOWN, origin, shown, version};

#[test]
fn an_address_is_shown_as_its_origin() {
	let cases = [
		("http://sonarr.example:8989", "http://sonarr.example:8989"),
		(
			"http://sonarr.example:8989/sonarr/",
			"http://sonarr.example:8989",
		),
		(
			"https://sonarr.example/base?apikey=x#y",
			"https://sonarr.example",
		),
		(
			"http://someone:hunter2@sonarr.example:8989/",
			"http://sonarr.example:8989",
		),
		("not an address", ""),
	];

	for (address, expected) in cases {
		assert_eq!(origin(address), expected, "{address}");
	}
}

#[test]
fn a_version_is_shown_only_when_it_reads_like_one() {
	assert_eq!(version("4.0.15.2941").as_deref(), Some("4.0.15.2941"));
	assert_eq!(
		version("1.2.3-beta+build_7").as_deref(),
		Some("1.2.3-beta+build_7")
	);
	assert_eq!(version(""), None);
	assert_eq!(version("4.0 <script>"), None);
	assert_eq!(version("4.0\n1"), None);
	assert_eq!(version(&"9".repeat(65)), None);
}

#[test]
fn text_an_app_sent_loses_its_control_characters_and_its_length() {
	assert_eq!(shown("a\u{1b}[31mred\r\n"), "a[31mred");
	let long = "x".repeat(SHOWN + 10);
	let cut = shown(&long);

	// The mark of the cut counts: nothing shown is longer than the limit
	assert_eq!(cut.chars().count(), SHOWN);
	assert_eq!(cut, format!("{}…", "x".repeat(SHOWN - 1)));
	assert_eq!(shown(&"y".repeat(SHOWN)), "y".repeat(SHOWN));
	assert_eq!(
		shown(&format!("{}\u{7}", "z".repeat(SHOWN))),
		"z".repeat(SHOWN)
	);
}
