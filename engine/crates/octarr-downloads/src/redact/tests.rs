use super::*;

const KEY: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn an_announce_address_keeps_its_scheme_host_and_port_only() {
	assert_eq!(
		tracker_url(&format!("https://tracker.example:8443/{KEY}/announce")),
		"https://tracker.example:8443"
	);
	assert_eq!(
		tracker_url(&format!(
			"http://tracker.example/announce.php?passkey={KEY}&uid=7"
		)),
		"http://tracker.example"
	);
	assert_eq!(
		tracker_url(&format!("udp://member:{KEY}@tracker.example:6969/announce")),
		"udp://tracker.example:6969"
	);
	assert_eq!(
		tracker_url("http://[2001:db8::1]:80/announce"),
		"http://[2001:db8::1]"
	);
	assert_eq!(tracker_url("not a url://at all"), HIDDEN);
}

#[test]
fn a_source_that_is_no_tracker_keeps_its_name() {
	assert_eq!(tracker_url("** [DHT] **"), "** [DHT] **");
	assert_eq!(tracker_url("** [PeX] **"), "** [PeX] **");
}

#[test]
fn a_message_loses_every_address_value_and_key_it_echoes() {
	let shown = message(&format!(
		"Failure (https://tracker.example/{KEY}/announce?passkey={KEY}): unregistered, key {KEY}, \
		 sent passkey={KEY}&info_hash=abc to tracker.example/{KEY}/announce"
	));

	assert!(!shown.contains(KEY), "{shown}");
	assert!(!shown.contains("passkey=0"), "{shown}");
	assert_eq!(
		shown,
		"Failure (https://tracker.example): unregistered, key [hidden], sent \
		 passkey=[hidden]&info_hash=[hidden] to tracker.example/[hidden]/announce"
	);
}

#[test]
fn a_plain_message_is_kept() {
	assert_eq!(message("Success"), "Success");
	assert_eq!(
		message("Torrent not registered with this tracker."),
		"Torrent not registered with this tracker."
	);
	// A long word without digits is a word
	assert_eq!(message("internationalization"), "internationalization");
}

#[test]
fn a_long_message_is_cut() {
	let shown = message(&"word ".repeat(200));

	assert_eq!(shown.chars().count(), 301);
	assert!(shown.ends_with('…'));
}

#[test]
fn a_tracker_s_message_loses_its_own_short_or_plain_key_however_it_echoes_it() {
	let url =
		"https://member:pa55@tracker.example/mySecretPasskeyXYZ/announce?pk=ab1&uid=k%2By%20z";
	let shown = tracker_message(
		"Unknown passkey mySecretPasskeyXYZ for user member (pa55), pk ab1, uid k%2By%20z or k+y z",
		url,
	);

	for secret in [
		"mySecretPasskeyXYZ",
		"member",
		"pa55",
		"ab1",
		"k%2By%20z",
		"k+y z",
	] {
		assert!(!shown.contains(secret), "{secret} in {shown}");
	}
	assert_eq!(
		shown,
		"Unknown passkey [hidden] for user [hidden] ([hidden]), pk [hidden], uid [hidden] or \
		 [hidden]"
	);
}

#[test]
fn a_tracker_s_message_keeps_the_plain_names_of_its_address() {
	assert_eq!(
		tracker_message(
			"announce failed: scrape not supported",
			"https://tracker.example/announce"
		),
		"announce failed: scrape not supported"
	);
	// A secret inside another goes with the longer one, and nothing is found inside what stands
	// for a secret
	assert_eq!(
		tracker_message(
			"key abcdef and hid",
			"https://tracker.example/abcdef/hid/announce"
		),
		"key [hidden] and [hidden]"
	);
}

#[test]
fn a_tracker_s_longer_secret_goes_even_inside_another_word() {
	let shown = tracker_message(
		"invalid keyXmySecretPasskeyXYZ",
		"https://tracker.example/mySecretPasskeyXYZ/announce",
	);

	assert!(!shown.contains("mySecretPasskeyXYZ"), "{shown}");
	assert_eq!(shown, "invalid keyX[hidden]");
}

#[test]
fn a_tracker_s_escaped_secret_goes_whatever_case_its_hex_digits_are_in() {
	let url = "https://tracker.example/AbcXyz/announce?pin=%7A";
	let shown = tracker_message(
		"PIN %7a, %7A or z; Zone, Z and abcxyz stay, AbcXyz goes",
		url,
	);

	// Only the digits of an escape match in either case: a letter stays as it is written
	assert_eq!(
		shown,
		"PIN [hidden], [hidden] or [hidden]; Zone, Z and abcxyz stay, [hidden] goes"
	);
}

#[test]
fn a_tracker_s_one_or_two_character_secret_goes_where_it_stands_alone() {
	let url = "https://tracker.example/announce?pin=xy&n=7&c=%41&s=a%2Fb";
	let shown = tracker_message(
		"Invalid PIN xy for yxy, xylophone and xy. Seven: 7 of 77; code A (A1) and a/b or a%2Fb",
		url,
	);

	assert_eq!(
		shown,
		"Invalid PIN [hidden] for yxy, xylophone and [hidden]. Seven: [hidden] of 77; code \
		 [hidden] (A1) and [hidden] or [hidden]"
	);
}
