//! The address a request is counted under, ported from `packages/app/src/server/client-address.ts`
//! with its test cases: one spelling per address, the `OCTARR_TRUST_PROXY` list with networks, the
//! socket peer unless it is a trusted proxy, then the nearest `X-Forwarded-For` hop from the right
//! that isn't one.
//!
//! The engine settles the address once and hands the web process exactly that one in
//! `X-Forwarded-For`, so both must decide alike while the app can still run without the engine.
//! Keep the two in step: a rule changed here changes there too.
//!
//! Trust matching puts every address and rule in IPv6 space (IPv4 as `::ffff:a.b.c.d`), the way
//! `node:net`'s `BlockList` compares them, and masks off the host bits of a rule's network.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use http::HeaderMap;

fn parse_v4(address: &str) -> Option<Ipv4Addr> {
	// Rust's parser refuses leading zeros, as `isIP` does
	address.parse().ok()
}

/// An IPv6 address without its zone, if the text is one. A zone (`%eth0`) names an interface, not
/// an address; `isIP` takes a non-empty one made of letters, digits and `-.:`.
fn parse_v6(address: &str) -> Option<Ipv6Addr> {
	let (host, zone) = match address.split_once('%') {
		Some((host, zone)) => (host, Some(zone)),
		None => (address, None),
	};

	let zone_ok = zone.is_none_or(|zone| {
		!zone.is_empty()
			&& zone
				.bytes()
				.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b':'))
	});

	if !zone_ok {
		return None;
	}

	host.parse().ok()
}

fn is_address(text: &str) -> bool {
	parse_v4(text).is_some() || parse_v6(text).is_some()
}

/// An address as a point in IPv6 space.
fn as_v6_bits(address: &str) -> Option<u128> {
	if let Some(v4) = parse_v4(address) {
		return Some(u128::from(v4.to_ipv6_mapped()));
	}

	parse_v6(address).map(u128::from)
}

fn canonical_ip(ip: IpAddr) -> IpAddr {
	match ip {
		IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
		IpAddr::V4(_) => ip,
	}
}

/// One spelling for each address, so a client isn't counted under several: IPv6 in its shortest
/// form without a zone, and an IPv4 address that a dual-stack socket reports as IPv6
/// (`::ffff:10.0.0.1`) as IPv4. Anything that isn't an IPv6 address comes back as it was.
#[must_use]
pub fn canonical_address(address: &str) -> String {
	parse_v6(address).map_or_else(
		|| address.to_owned(),
		|v6| canonical_ip(IpAddr::V6(v6)).to_string(),
	)
}

/// `String.prototype.trim` for a header value: the whitespace JavaScript strips among the
/// characters a header can hold. Rust's `trim` would also strip U+0085, which JavaScript keeps.
fn trim(text: &str) -> &str {
	text.trim_matches(|character: char| {
		matches!(
			character,
			'\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}'
		)
	})
}

/// A header's values as `Headers.get` hands them to the app: joined with `, ` and read as
/// Latin-1, so a byte outside ASCII makes its hop invalid instead of vanishing.
fn header_text(headers: &HeaderMap, name: &str) -> Option<String> {
	let mut values = headers.get_all(name).iter().peekable();
	values.peek()?;

	Some(
		values
			.map(|value| value.as_bytes().iter().copied().map(char::from).collect())
			.collect::<Vec<String>>()
			.join(", "),
	)
}

/// The other end of a connection, in the one spelling [`canonical_address`] gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peer(IpAddr);

impl Peer {
	#[must_use]
	pub fn new(ip: IpAddr) -> Self {
		Self(canonical_ip(ip))
	}

	#[must_use]
	pub fn ip(self) -> IpAddr {
		self.0
	}
}

impl fmt::Display for Peer {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		self.0.fmt(f)
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rule {
	network: u128,
	mask: u128,
}

fn prefix_mask(prefix: u32) -> u128 {
	if prefix == 0 {
		0
	} else {
		u128::MAX << (128 - prefix)
	}
}

fn parse_rule(entry: &str) -> Result<Rule, String> {
	let not_an_address =
		|| format!("\"{entry}\" is not an IP address or a network such as 10.0.0.0/24");
	let mut parts = entry.split('/');
	let address = parts.next().unwrap_or_default();
	let prefix = parts.next();

	// A zone names an interface of the machine that wrote it, which no rule can match on
	if parts.next().is_some() || address.contains('%') {
		return Err(not_an_address());
	}

	let (bits, width) = match (parse_v4(address), parse_v6(address)) {
		(Some(v4), _) => (u128::from(v4.to_ipv6_mapped()), 32),
		(None, Some(v6)) => (u128::from(v6), 128),
		(None, None) => return Err(not_an_address()),
	};

	let prefix = match prefix {
		None => width,
		Some(text) => text
			.bytes()
			.all(|byte| byte.is_ascii_digit())
			.then(|| text.parse::<u32>().ok())
			.flatten()
			.filter(|prefix| *prefix <= width)
			.ok_or_else(|| {
				format!("\"{entry}\" has a prefix length that doesn't fit its address")
			})?,
	};

	// An IPv4 rule covers its addresses inside `::ffff:0:0/96`
	let mask = prefix_mask(prefix + (128 - width));

	Ok(Rule {
		network: bits & mask,
		mask,
	})
}

/// What is wrong with one `OCTARR_TRUST_PROXY` entry, or `None` when it is an address or a
/// network.
#[must_use]
pub fn trust_entry_problem(entry: &str) -> Option<String> {
	parse_rule(entry).err()
}

/// The proxies whose `X-Forwarded-For` is believed (`OCTARR_TRUST_PROXY`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrustedProxies {
	rules: Vec<Rule>,
	entries: Vec<String>,
}

impl TrustedProxies {
	/// Reads a comma list of addresses and networks: each entry trimmed, empty ones dropped. `Err`
	/// holds what is wrong with every entry that isn't one.
	pub fn parse(value: &str) -> Result<Self, Vec<String>> {
		let entries: Vec<&str> = value
			.split(',')
			.map(trim)
			.filter(|entry| !entry.is_empty())
			.collect();
		let mut rules = Vec::with_capacity(entries.len());
		let mut problems = Vec::new();

		for entry in &entries {
			match parse_rule(entry) {
				Ok(rule) => rules.push(rule),
				Err(problem) => problems.push(problem),
			}
		}

		if !problems.is_empty() {
			return Err(problems);
		}

		Ok(Self {
			rules,
			entries: entries.into_iter().map(str::to_owned).collect(),
		})
	}

	/// The entries as configured.
	#[must_use]
	pub fn entries(&self) -> &[String] {
		&self.entries
	}

	/// Whether no proxy is trusted.
	#[must_use]
	pub fn is_empty(&self) -> bool {
		self.rules.is_empty()
	}

	/// Whether `address` is an IP address inside one of the rules.
	#[must_use]
	pub fn is_trusted(&self, address: &str) -> bool {
		as_v6_bits(address).is_some_and(|bits| {
			self.rules
				.iter()
				.any(|rule| bits & rule.mask == rule.network)
		})
	}

	/// The address a request is counted under: the socket `peer`, or, when the peer is a trusted
	/// proxy, the nearest `X-Forwarded-For` hop that isn't one.
	///
	/// Read from the right, so a client can't pick its own address by sending the header itself,
	/// and believed only from a listed proxy, so nobody can when there is no proxy at all. A hop
	/// that isn't an address ends the walk at the peer.
	#[must_use]
	pub fn client_address(&self, peer: &str, forwarded_for: Option<&str>) -> String {
		let direct = canonical_address(peer);

		if !self.is_trusted(&direct) {
			return direct;
		}

		let hops = forwarded_for
			.unwrap_or_default()
			.split(',')
			.map(|hop| canonical_address(trim(hop)))
			.filter(|hop| !hop.is_empty());

		for hop in hops.rev() {
			if !is_address(&hop) {
				return direct;
			}

			if !self.is_trusted(&hop) {
				return hop;
			}
		}

		direct
	}

	/// [`client_address`](Self::client_address) for a request: its socket peer and its
	/// `X-Forwarded-For` headers.
	#[must_use]
	pub fn client_address_of(&self, peer: Peer, headers: &HeaderMap) -> String {
		self.client_address(
			&peer.to_string(),
			header_text(headers, "x-forwarded-for").as_deref(),
		)
	}
}

/// The scheme the browser used, as the engine tells the web process in `X-Forwarded-Proto`: `https`
/// when the public origin is https, or when a trusted proxy said so; otherwise `http`. The engine
/// itself never ends TLS, and a claim from anyone but a listed proxy is not believed.
///
/// Of a list, only the last element is the proxy's own word: a proxy that appends leaves what the
/// client sent in front of it. So a trusted proxy must set this header or append to it; one that
/// passes the client's through unchanged lets the client choose.
#[must_use]
pub fn forwarded_proto(
	trusted: &TrustedProxies,
	peer: Peer,
	headers: &HeaderMap,
	origin_is_https: bool,
) -> &'static str {
	if origin_is_https {
		return "https";
	}

	let said_https = header_text(headers, "x-forwarded-proto").is_some_and(|value| {
		value
			.rsplit(',')
			.next()
			.is_some_and(|nearest| trim(nearest).eq_ignore_ascii_case("https"))
	});

	if said_https && trusted.is_trusted(&peer.to_string()) {
		"https"
	} else {
		"http"
	}
}

#[cfg(test)]
mod tests {
	use http::HeaderValue;

	use super::*;

	fn trust(value: &str) -> TrustedProxies {
		TrustedProxies::parse(value).unwrap_or_else(|problems| panic!("{problems:?}"))
	}

	fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
		let mut map = HeaderMap::new();

		for (name, value) in pairs {
			map.append(*name, HeaderValue::from_static(value));
		}

		map
	}

	fn peer(address: &str) -> Peer {
		Peer::new(address.parse().unwrap_or_else(|e| panic!("{address}: {e}")))
	}

	#[test]
	fn is_the_socket_peer_when_no_proxy_is_trusted_whatever_the_header_says() {
		assert_eq!(
			trust("").client_address("10.0.0.5", Some("203.0.113.9")),
			"10.0.0.5"
		);
	}

	#[test]
	fn ignores_the_header_from_a_peer_that_is_not_a_trusted_proxy() {
		assert_eq!(
			trust("10.0.0.2").client_address("10.0.0.5", Some("203.0.113.9")),
			"10.0.0.5"
		);
	}

	#[test]
	fn takes_the_nearest_hop_that_is_not_a_trusted_proxy() {
		let trusted = trust("10.0.0.0/24");

		assert_eq!(
			trusted.client_address("10.0.0.2", Some("203.0.113.9")),
			"203.0.113.9"
		);
		assert_eq!(
			trusted.client_address("10.0.0.2", Some("203.0.113.9, 10.0.0.3")),
			"203.0.113.9"
		);
	}

	#[test]
	fn does_not_believe_an_address_the_client_put_in_front_of_the_real_one() {
		assert_eq!(
			trust("10.0.0.2").client_address("10.0.0.2", Some("1.2.3.4, 203.0.113.9")),
			"203.0.113.9"
		);
	}

	#[test]
	fn falls_back_to_the_peer_when_the_header_is_missing_all_proxies_or_not_an_address() {
		let trusted = trust("10.0.0.2");

		assert_eq!(trusted.client_address("10.0.0.2", None), "10.0.0.2");
		assert_eq!(
			trusted.client_address("10.0.0.2", Some("10.0.0.2")),
			"10.0.0.2"
		);
		assert_eq!(
			trusted.client_address("10.0.0.2", Some("203.0.113.9, nonsense")),
			"10.0.0.2"
		);
	}

	#[test]
	fn reads_an_ipv4_peer_that_a_dual_stack_socket_reports_as_ipv6() {
		let trusted = trust("10.0.0.2");

		assert_eq!(
			trusted.client_address("::ffff:10.0.0.2", Some("203.0.113.9")),
			"203.0.113.9"
		);
		assert_eq!(trusted.client_address("::ffff:10.0.0.5", None), "10.0.0.5");
	}

	#[test]
	fn gives_every_spelling_of_one_address_the_same_result() {
		for spelling in [
			"2001:db8::1",
			"2001:0db8:0000:0000:0000:0000:0000:0001",
			"2001:DB8:0:0::1",
		] {
			assert_eq!(canonical_address(spelling), "2001:db8::1");
		}

		assert_eq!(canonical_address("::ffff:10.0.0.2"), "10.0.0.2");
		assert_eq!(canonical_address("::ffff:a00:2"), "10.0.0.2");
		assert_eq!(canonical_address("fe80::1%en0"), "fe80::1");
		assert_eq!(canonical_address("10.0.0.2"), "10.0.0.2");
		assert_eq!(canonical_address("nonsense"), "nonsense");
	}

	#[test]
	fn writes_ipv6_the_way_the_url_parser_does() {
		// The first of the longest runs of zero groups collapses, and a lone zero group stays
		assert_eq!(
			canonical_address("2001:db8:0:0:1:0:0:1"),
			"2001:db8::1:0:0:1"
		);
		assert_eq!(
			canonical_address("2001:db8:0:1:1:1:1:1"),
			"2001:db8:0:1:1:1:1:1"
		);
		assert_eq!(canonical_address("0:0:0:0:0:0:0:0"), "::");
		assert_eq!(canonical_address("::1.2.3.4"), "::102:304");
		assert_eq!(canonical_address("fe80::1%"), "fe80::1%");
	}

	#[test]
	fn counts_a_forwarded_address_the_same_however_the_proxy_spelled_it() {
		let trusted = trust("10.0.0.2");

		assert_eq!(
			trusted.client_address("10.0.0.2", Some("2001:0db8:0000:0000:0000:0000:0000:0001")),
			"2001:db8::1"
		);
		assert_eq!(
			trusted.client_address("::ffff:a00:2", Some("::ffff:cb00:7109")),
			"203.0.113.9"
		);
	}

	#[test]
	fn trusts_ipv6_addresses_and_networks() {
		assert_eq!(
			trust("fd00::/8").client_address("fd00::2", Some("2001:db8::1")),
			"2001:db8::1"
		);
	}

	#[test]
	fn accepts_addresses_and_networks_as_entries_and_refuses_the_rest() {
		for entry in ["10.0.0.2", "10.0.0.0/24", "::1", "fd00::/8", "0.0.0.0/0"] {
			assert_eq!(trust_entry_problem(entry), None, "{entry}");
		}

		for entry in [
			"proxy.lan",
			"10.0.0.0/33",
			"10.0.0.0/",
			"10.0.0.0/8/8",
			"fd00::/129",
			"10.0.0.0/-1",
			"fe80::1%en0",
			"",
		] {
			assert!(trust_entry_problem(entry).is_some(), "{entry}");
		}
	}

	#[test]
	fn says_what_is_wrong_with_each_entry_of_a_list() {
		assert_eq!(
			TrustedProxies::parse("10.0.0.2, proxy.lan ,, 10.0.0.0/33"),
			Err(vec![
				"\"proxy.lan\" is not an IP address or a network such as 10.0.0.0/24".to_owned(),
				"\"10.0.0.0/33\" has a prefix length that doesn't fit its address".to_owned(),
			])
		);
		assert_eq!(
			trust(" 10.0.0.2 ,, ::1 ").entries(),
			["10.0.0.2".to_owned(), "::1".to_owned()]
		);
		assert!(trust("").is_empty());
	}

	#[test]
	fn masks_the_host_bits_of_a_network() {
		let trusted = trust("10.0.0.77/24, 2001:db8::1/32");

		assert!(trusted.is_trusted("10.0.0.1"));
		assert!(!trusted.is_trusted("10.0.1.1"));
		assert!(trusted.is_trusted("2001:db8:ffff::1"));
		assert!(!trusted.is_trusted("2001:db9::1"));
		assert!(!trusted.is_trusted("nonsense"));
	}

	#[test]
	fn reads_repeated_headers_as_one_list_and_other_bytes_as_no_address() {
		let trusted = trust("10.0.0.2");
		let repeated = headers(&[
			("x-forwarded-for", "1.2.3.4"),
			("x-forwarded-for", "203.0.113.9"),
		]);

		assert_eq!(
			trusted.client_address_of(peer("10.0.0.2"), &repeated),
			"203.0.113.9"
		);

		let mut odd = HeaderMap::new();
		odd.insert(
			"x-forwarded-for",
			HeaderValue::from_bytes(b"203.0.113.9\x85").unwrap_or_else(|e| panic!("{e}")),
		);

		assert_eq!(
			trusted.client_address_of(peer("10.0.0.2"), &odd),
			"10.0.0.2"
		);
		assert_eq!(
			trusted.client_address_of(peer("::ffff:10.0.0.5"), &HeaderMap::new()),
			"10.0.0.5"
		);
	}

	#[test]
	fn a_peer_is_spelled_one_way() {
		assert_eq!(peer("::ffff:127.0.0.1").to_string(), "127.0.0.1");
		assert_eq!(peer("2001:DB8::1").to_string(), "2001:db8::1");
	}

	#[test]
	fn the_scheme_is_https_for_an_https_origin_or_when_a_trusted_proxy_says_so() {
		let trusted = trust("10.0.0.2");
		let https = headers(&[("x-forwarded-proto", "HTTPS")]);
		let none = HeaderMap::new();

		assert_eq!(
			forwarded_proto(&trusted, peer("10.0.0.5"), &none, true),
			"https"
		);
		assert_eq!(
			forwarded_proto(&trusted, peer("10.0.0.2"), &https, false),
			"https"
		);
		assert_eq!(
			forwarded_proto(&trusted, peer("10.0.0.2"), &none, false),
			"http"
		);
		// Anyone can send the header; only a listed proxy is believed
		assert_eq!(
			forwarded_proto(&trusted, peer("10.0.0.5"), &https, false),
			"http"
		);
	}

	#[test]
	fn the_scheme_is_the_one_the_nearest_trusted_hop_wrote() {
		let trusted = trust("10.0.0.2");
		let said = |pairs: &[(&'static str, &'static str)]| {
			forwarded_proto(&trusted, peer("10.0.0.2"), &headers(pairs), false)
		};

		// A proxy that appends leaves the client's own claim in front of its word
		assert_eq!(said(&[("x-forwarded-proto", "https, http")]), "http");
		assert_eq!(said(&[("x-forwarded-proto", "http, https")]), "https");
		assert_eq!(said(&[("x-forwarded-proto", "https,")]), "http");
		// Appended as a line of its own
		assert_eq!(
			said(&[
				("x-forwarded-proto", "https"),
				("x-forwarded-proto", "http")
			]),
			"http"
		);
		assert_eq!(
			said(&[
				("x-forwarded-proto", "http"),
				("x-forwarded-proto", "https")
			]),
			"https"
		);
	}
}
