//! The two passkey ceremonies, checked by `webauthn-rs`: making a passkey for a signed-in user,
//! and signing in with one that names its user itself.
//!
//! The library keeps what an answer is checked against as a state value; it is stored with the
//! challenge's row and read back when the answer comes. What goes to the browser is written here,
//! in the shape `packages/app/src/lib/passkey-json.ts` reads, from the values the library chose.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{Value, json};
use url::Url;
use uuid::Uuid;
use webauthn_rs::prelude::{
	Credential, DiscoverableAuthentication, Passkey as Key, PasskeyRegistration,
	PublicKeyCredential, RegisterPublicKeyCredential, Webauthn, WebauthnBuilder, WebauthnError,
};

use super::AuthError;
use super::challenges::{self, Binding, Purpose};
use super::passkeys::{self, MAX_PASSKEYS, Stored};
use super::sessions::Session;

/// How long a browser lets a passkey prompt stay open.
const PROMPT_TIMEOUT: Duration = Duration::from_mins(1);

/// Everything an authenticator sends is base64url. The cap is far above a real answer, and keeps
/// an absurd one away from the decoder.
const ENCODED_MAX: usize = 16_384;

/// The most transports an answer may name.
const TRANSPORTS_MAX: usize = 16;

/// The reason when the library gave none worth passing on.
pub(crate) const UNCHECKED: &str = "the answer could not be checked";

pub(crate) const NO_CHALLENGE: &str = "the challenge is unknown, expired or already used";

/// The site as passkeys know it.
#[derive(Debug, Clone)]
pub struct RelyingParty {
	/// The host name passkeys are bound to, without scheme or port. A browser only offers a
	/// passkey on the host it was made for.
	pub id: String,
	/// The origin a browser reports when one of our own pages asks for a passkey.
	pub origin: String,
	site: Webauthn,
}

/// Where a request's passkeys belong: the configured origin when there is one, otherwise the host
/// the browser asked for, with the scheme the engine settled on. `None` when the request names no
/// host passkeys can be bound to; an IP address is none, and no browser offers passkeys on one.
///
/// The host is believed for the same reason the origin check believes it: a visitor's browser
/// sends the host it is really on, and a passkey made for another host is of no use here.
#[must_use]
pub fn relying_party(
	public_origin: Option<&str>,
	host: Option<&str>,
	proto: &str,
) -> Option<RelyingParty> {
	let named = match public_origin {
		Some(origin) => origin.to_owned(),
		None => format!("{proto}://{}", host?),
	};
	// Through the parser, so a default port a client spelled out is dropped the way browsers drop it
	let url = Url::parse(&named).ok()?;
	let id = url.host_str()?.to_owned();
	let origin = url.origin().ascii_serialization();
	let site = WebauthnBuilder::new(&id, &Url::parse(&origin).ok()?)
		.ok()?
		.rp_name("octarr")
		.timeout(PROMPT_TIMEOUT)
		.build()
		.ok()?;

	Some(RelyingParty { id, origin, site })
}

/// What goes to the browser to start a passkey prompt, and the id of the challenge inside for its
/// cookie.
#[derive(Debug, Clone, PartialEq)]
pub struct Ceremony {
	pub challenge_id: String,
	pub options: Value,
}

/// The credential part every answer of a browser has.
#[derive(Debug, Clone, Deserialize)]
pub struct Sent<Response> {
	id: String,
	#[serde(rename = "rawId")]
	raw_id: String,
	#[serde(rename = "type")]
	kind: String,
	response: Response,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Attestation {
	#[serde(rename = "clientDataJSON")]
	client_data: String,
	#[serde(rename = "attestationObject")]
	object: String,
	#[serde(default)]
	transports: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Assertion {
	#[serde(rename = "clientDataJSON")]
	client_data: String,
	#[serde(rename = "authenticatorData")]
	authenticator_data: String,
	signature: String,
	#[serde(rename = "userHandle", default)]
	user_handle: Option<String>,
}

/// What the account page posts once the browser has made a passkey.
#[derive(Debug, Clone, Deserialize)]
pub struct RegistrationBody {
	/// What the user typed to tell this passkey from their others. May be empty.
	#[serde(default)]
	pub name: String,
	pub response: Sent<Attestation>,
}

/// What the sign-in page posts once a passkey has answered.
#[derive(Debug, Clone, Deserialize)]
pub struct AuthenticationBody {
	/// Where the visitor was headed, as the sign-in page's `next` parameter has it.
	#[serde(default)]
	pub next: Option<String>,
	pub response: Sent<Assertion>,
}

fn encoded(values: &[&str]) -> bool {
	values.iter().all(|value| value.len() <= ENCODED_MAX)
}

impl<Response> Sent<Response> {
	fn is_a_credential(&self) -> bool {
		self.kind == "public-key" && encoded(&[&self.id, &self.raw_id])
	}
}

impl RegistrationBody {
	/// The body of a request, or `None` when it isn't JSON of the expected shape. What the
	/// extensions answered is left behind: they change nothing here.
	#[must_use]
	pub fn parse(body: &[u8]) -> Option<Self> {
		let body: Self = serde_json::from_slice(body).ok()?;
		let response = &body.response.response;

		(body.response.is_a_credential()
			&& encoded(&[&response.client_data, &response.object])
			&& response.transports.len() <= TRANSPORTS_MAX)
			.then_some(body)
	}
}

impl AuthenticationBody {
	/// The body of a request, or `None` when it isn't JSON of the expected shape.
	#[must_use]
	pub fn parse(body: &[u8]) -> Option<Self> {
		let body: Self = serde_json::from_slice(body).ok()?;
		let response = &body.response.response;

		(body.response.is_a_credential()
			&& encoded(&[
				&response.client_data,
				&response.authenticator_data,
				&response.signature,
				response.user_handle.as_deref().unwrap_or_default(),
			]))
		.then_some(body)
	}

	/// The id of the passkey that answered, as it is stored.
	#[must_use]
	pub(crate) fn passkey_id(&self) -> &str {
		&self.response.raw_id
	}
}

fn state_error(error: impl std::fmt::Display) -> AuthError {
	AuthError::Passkey(error.to_string())
}

/// Why the library turned an answer down, in words that help whoever reads the log: it is usually
/// an address that doesn't match the one octarr sees.
fn reason(error: &WebauthnError, rp: &RelyingParty) -> String {
	match error {
		WebauthnError::InvalidRPOrigin => {
			format!("the answer was made on another origin than {}", rp.origin)
		}
		WebauthnError::InvalidRPIDHash => {
			format!("the answer was made for another RP ID than {}", rp.id)
		}
		WebauthnError::UserNotVerified => {
			"the authenticator did not check who was using it (user verification)".to_owned()
		}
		WebauthnError::MismatchedChallenge => "the answer carries another challenge".to_owned(),
		WebauthnError::CredentialPossibleCompromise => {
			"the counter did not move past the stored one".to_owned()
		}
		WebauthnError::AuthenticationFailure => "the signature does not match".to_owned(),
		other => other.to_string(),
	}
}

/// Starts adding a passkey to the session's user, in a write transaction. `None` when they
/// already have as many as allowed.
pub(crate) fn begin_registration(
	connection: &Connection,
	rp: &RelyingParty,
	session: &Session,
	challenge_id: &str,
	now: i64,
) -> Result<Option<Value>, AuthError> {
	let existing = passkeys::list(connection, session.user.id)?;

	if i64::try_from(existing.len()).unwrap_or(i64::MAX) >= MAX_PASSKEYS {
		return Ok(None);
	}

	let exclude = existing
		.iter()
		.filter_map(|stored| URL_SAFE_NO_PAD.decode(&stored.passkey.id).ok())
		.collect();
	let username = &session.user.username;
	// The user's id comes back with every sign-in. It is random, so it says nothing about them.
	let (creation, state) = rp
		.site
		.start_passkey_registration(session.user.id, username, username, Some(exclude))
		.map_err(state_error)?;
	let state = serde_json::to_string(&state).map_err(state_error)?;

	challenges::create(
		connection,
		challenge_id,
		Binding {
			purpose: Purpose::Registration,
			session_id: Some(&session.id),
		},
		&state,
		now,
	)?;

	let options = creation.public_key;
	let mut algorithms = options.pub_key_cred_params;
	// ES256 first: it is what nearly every authenticator makes, and a browser takes the first it can
	algorithms.sort_by_key(|parameter| parameter.alg != -7);

	Ok(Some(json!({
		"rp": { "id": rp.id, "name": "octarr" },
		"user": {
			"id": URL_SAFE_NO_PAD.encode(&options.user.id),
			"name": username,
			"displayName": username,
		},
		"challenge": URL_SAFE_NO_PAD.encode(&options.challenge),
		"pubKeyCredParams": algorithms
			.iter()
			.map(|parameter| json!({ "alg": parameter.alg, "type": "public-key" }))
			.collect::<Vec<_>>(),
		"timeout": options.timeout,
		// Nothing here depends on the make of the authenticator, so it isn't asked to prove one
		"attestation": "none",
		// An authenticator that already holds a passkey for this user refuses to make a second
		"excludeCredentials": existing
			.iter()
			.map(|stored| json!({
				"id": stored.passkey.id,
				"type": "public-key",
				"transports": stored.passkey.transports,
			}))
			.collect::<Vec<_>>(),
		// Discoverable, so sign-in needs no username, and verified, so the passkey alone is enough
		"authenticatorSelection": {
			"residentKey": "required",
			"requireResidentKey": true,
			"userVerification": "required",
		},
		"extensions": { "credProps": true },
	})))
}

/// A passkey an authenticator made, checked and ready to store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NewCredential {
	/// The credential id, in base64url.
	pub id: String,
	/// The library's own record of the credential.
	pub credential: String,
	pub counter: u32,
	pub transports: Vec<String>,
	pub backup_eligible: bool,
	pub backed_up: bool,
}

/// Checks an authenticator's answer to a challenge for adding a passkey against the state that
/// challenge was stored with. `Err` is the reason for the log. The library refuses an answer
/// without user verification.
pub(crate) fn check_registration(
	rp: &RelyingParty,
	state: &str,
	sent: &Sent<Attestation>,
) -> Result<NewCredential, String> {
	let state: PasskeyRegistration =
		serde_json::from_str(state).map_err(|_| UNCHECKED.to_owned())?;
	// Only the fields the check reads, in the library's own shape, so it does the decoding
	let answer: RegisterPublicKeyCredential = serde_json::from_value(json!({
		"id": sent.id,
		"rawId": sent.raw_id,
		"type": sent.kind,
		"response": {
			"clientDataJSON": sent.response.client_data,
			"attestationObject": sent.response.object,
		},
	}))
	.map_err(|error| format!("the answer is not a passkey's: {error}"))?;

	let key = rp
		.site
		.finish_passkey_registration(&answer, &state)
		.map_err(|error| reason(&error, rp))?;
	let credential = serde_json::to_string(&key).map_err(|_| UNCHECKED.to_owned())?;
	let id = URL_SAFE_NO_PAD.encode(key.cred_id());
	let internals = Credential::from(key);

	Ok(NewCredential {
		id,
		credential,
		counter: internals.counter,
		transports: passkeys::known_transports(&sent.response.transports),
		backup_eligible: internals.backup_eligible,
		backed_up: internals.backup_state,
	})
}

/// Starts a sign-in, in a write transaction. No passkey is named, so the browser offers whichever
/// ones it holds for this site.
pub(crate) fn begin_authentication(
	connection: &Connection,
	rp: &RelyingParty,
	challenge_id: &str,
	now: i64,
) -> Result<Value, AuthError> {
	let (request, state) = rp
		.site
		.start_discoverable_authentication()
		.map_err(state_error)?;
	let state = serde_json::to_string(&state).map_err(state_error)?;

	challenges::create(
		connection,
		challenge_id,
		Binding {
			purpose: Purpose::Authentication,
			session_id: None,
		},
		&state,
		now,
	)?;

	let options = request.public_key;

	Ok(json!({
		"challenge": URL_SAFE_NO_PAD.encode(&options.challenge),
		"rpId": options.rp_id,
		"timeout": options.timeout,
		"userVerification": "required",
	}))
}

/// A sign-in that checked out. Nothing is written yet: see
/// [`record_use`](super::passkeys::record_use).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Verified {
	/// The counter the authenticator reported, to store in place of the one this was checked
	/// against.
	pub counter: u32,
	pub backed_up: bool,
	/// The library's record of the credential, with both in it.
	pub credential: String,
}

/// Checks an authenticator's answer to a sign-in challenge against the passkey it names. `Err` is
/// the reason for the log. The library refuses an answer without user verification, and one whose
/// counter did not move past the stored one unless both are zero, which is how an authenticator
/// that doesn't count reports.
pub(crate) fn check_authentication(
	rp: &RelyingParty,
	state: &str,
	stored: &Stored,
	sent: &Sent<Assertion>,
) -> Result<Verified, String> {
	const OTHER_USER: &str = "the passkey answered for another user";

	let state: DiscoverableAuthentication =
		serde_json::from_str(state).map_err(|_| UNCHECKED.to_owned())?;
	let answer: PublicKeyCredential = serde_json::from_value(json!({
		"id": sent.id,
		"rawId": sent.raw_id,
		"type": sent.kind,
		"response": {
			"clientDataJSON": sent.response.client_data,
			"authenticatorData": sent.response.authenticator_data,
			"signature": sent.response.signature,
			"userHandle": sent.response.user_handle,
		},
	}))
	.map_err(|error| format!("the answer is not a passkey's: {error}"))?;

	// A discoverable passkey answers with the user it was made for, who must be the one it is
	// stored under
	let user: Option<Uuid> = rp
		.site
		.identify_discoverable_authentication(&answer)
		.ok()
		.map(|(user, _)| user);

	if user != Some(stored.user_id) {
		return Err(OTHER_USER.to_owned());
	}

	let mut key: Key =
		serde_json::from_str(&stored.credential).map_err(|_| UNCHECKED.to_owned())?;
	let result = rp
		.site
		.finish_discoverable_authentication_v2(&answer, state, &key)
		.map_err(|error| reason(&error, rp))?;

	key.update_credential(&result);

	Ok(Verified {
		counter: result.counter(),
		backed_up: result.backup_state(),
		credential: serde_json::to_string(&key).map_err(|_| UNCHECKED.to_owned())?,
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	fn party(
		public_origin: Option<&str>,
		host: Option<&str>,
		proto: &str,
	) -> Option<(String, String)> {
		relying_party(public_origin, host, proto).map(|rp| (rp.id, rp.origin))
	}

	fn named(id: &str, origin: &str) -> (String, String) {
		(id.to_owned(), origin.to_owned())
	}

	#[test]
	fn is_the_configured_origin_when_there_is_one_whatever_the_request_says() {
		assert_eq!(
			party(
				Some("https://octarr.example"),
				Some("internal:7575"),
				"http"
			),
			Some(named("octarr.example", "https://octarr.example"))
		);
		assert_eq!(
			party(Some("http://octarr.lan:7575"), None, "http"),
			Some(named("octarr.lan", "http://octarr.lan:7575"))
		);
	}

	#[test]
	fn is_otherwise_the_host_the_browser_asked_for() {
		assert_eq!(
			party(None, Some("octarr.lan:7575"), "http"),
			Some(named("octarr.lan", "http://octarr.lan:7575"))
		);
		assert_eq!(
			party(None, Some("localhost:7575"), "http"),
			Some(named("localhost", "http://localhost:7575"))
		);
	}

	#[test]
	fn takes_https_from_the_scheme_the_engine_settled_on() {
		assert_eq!(
			party(None, Some("octarr.example"), "https"),
			Some(named("octarr.example", "https://octarr.example"))
		);
	}

	#[test]
	fn writes_the_origin_the_way_a_browser_does() {
		assert_eq!(
			party(None, Some("Octarr.LAN:80"), "http"),
			Some(named("octarr.lan", "http://octarr.lan"))
		);
	}

	#[test]
	fn is_nothing_for_a_request_that_names_no_usable_host() {
		assert_eq!(party(None, None, "http"), None);
		assert_eq!(party(None, Some("not a host"), "http"), None);
		assert_eq!(party(None, Some(""), "http"), None);
	}

	#[test]
	fn is_nothing_for_an_address_where_no_browser_offers_passkeys() {
		assert_eq!(party(None, Some("192.0.2.7:7575"), "http"), None);
		assert_eq!(party(None, Some("[::1]:7575"), "http"), None);
		assert_eq!(party(Some("http://192.0.2.7:7575"), None, "http"), None);
	}

	const REGISTRATION: &str = r#"{
		"name": "MacBook",
		"extra": true,
		"response": {
			"id": "aWQ",
			"rawId": "aWQ",
			"type": "public-key",
			"authenticatorAttachment": "platform",
			"clientExtensionResults": { "credProps": { "rk": true } },
			"response": {
				"clientDataJSON": "e30",
				"attestationObject": "o2M",
				"transports": ["internal", "hybrid"],
				"publicKeyAlgorithm": -7
			}
		}
	}"#;

	fn without(body: &str, part: &str) -> String {
		assert!(body.contains(part), "{part}");
		body.replace(part, "")
	}

	#[test]
	fn reads_what_a_browser_posts_after_making_a_passkey_and_leaves_the_rest_behind() {
		let Some(body) = RegistrationBody::parse(REGISTRATION.as_bytes()) else {
			panic!("the body did not parse");
		};

		assert_eq!(body.name, "MacBook");
		assert_eq!(body.response.id, "aWQ");
		assert_eq!(body.response.raw_id, "aWQ");
		assert_eq!(body.response.response.client_data, "e30");
		assert_eq!(body.response.response.object, "o2M");
		assert_eq!(body.response.response.transports, ["internal", "hybrid"]);
	}

	#[test]
	fn goes_without_a_name_and_without_transports() {
		let plain = without(
			&without(REGISTRATION, "\"name\": \"MacBook\","),
			"\"transports\": [\"internal\", \"hybrid\"],",
		);

		let Some(body) = RegistrationBody::parse(plain.as_bytes()) else {
			panic!("the body did not parse");
		};

		assert_eq!(body.name, "");
		assert_eq!(body.response.response.transports, Vec::<String>::new());
	}

	#[test]
	fn drops_a_transport_it_does_not_know_and_keeps_the_rest() {
		let odd = REGISTRATION.replace("\"hybrid\"", "\"teleport\", \"usb\"");

		let Some(body) = RegistrationBody::parse(odd.as_bytes()) else {
			panic!("the body did not parse");
		};

		assert_eq!(
			passkeys::known_transports(&body.response.response.transports),
			["internal", "usb"]
		);
	}

	#[test]
	fn refuses_an_answer_that_is_no_passkey_or_far_too_large_to_be_one() {
		let long = "A".repeat(ENCODED_MAX + 1);
		let many = format!("[{}]", vec!["\"usb\""; TRANSPORTS_MAX + 1].join(","));
		let refused = [
			"",
			"not json",
			"[]",
			"{}",
			r#"{"response": null}"#,
			&REGISTRATION.replace("\"public-key\"", "\"password\""),
			&REGISTRATION.replace("\"name\": \"MacBook\"", "\"name\": 7"),
			&REGISTRATION.replace("\"name\": \"MacBook\"", "\"name\": null"),
			&REGISTRATION.replace("\"e30\"", "7"),
			&REGISTRATION.replace("e30", &long),
			&REGISTRATION.replace("o2M", &long),
			&REGISTRATION.replace("\"rawId\": \"aWQ\"", &format!("\"rawId\": \"{long}\"")),
			&REGISTRATION.replace("[\"internal\", \"hybrid\"]", &many),
			&REGISTRATION.replace("[\"internal\", \"hybrid\"]", "[1]"),
			&without(REGISTRATION, "\"attestationObject\": \"o2M\","),
		];

		for body in refused {
			assert!(
				RegistrationBody::parse(body.as_bytes()).is_none(),
				"{}",
				&body[..body.len().min(200)]
			);
		}

		let at_the_cap = REGISTRATION.replace("e30", &"A".repeat(ENCODED_MAX));
		assert!(RegistrationBody::parse(at_the_cap.as_bytes()).is_some());
	}

	const AUTHENTICATION: &str = r#"{
		"next": "/settings/account",
		"response": {
			"id": "aWQ",
			"rawId": "aWQ",
			"type": "public-key",
			"clientExtensionResults": {},
			"response": {
				"clientDataJSON": "e30",
				"authenticatorData": "ZGF0YQ",
				"signature": "c2ln",
				"userHandle": "dXNlcg"
			}
		}
	}"#;

	#[test]
	fn reads_what_a_browser_posts_after_a_passkey_answered_with_or_without_a_way_back() {
		let Some(body) = AuthenticationBody::parse(AUTHENTICATION.as_bytes()) else {
			panic!("the body did not parse");
		};

		assert_eq!(body.next.as_deref(), Some("/settings/account"));
		assert_eq!(body.passkey_id(), "aWQ");
		assert_eq!(body.response.response.authenticator_data, "ZGF0YQ");
		assert_eq!(body.response.response.signature, "c2ln");
		assert_eq!(
			body.response.response.user_handle.as_deref(),
			Some("dXNlcg")
		);

		for way_back in ["\"next\": null,", ""] {
			let plain = AUTHENTICATION.replace("\"next\": \"/settings/account\",", way_back);

			let Some(body) = AuthenticationBody::parse(plain.as_bytes()) else {
				panic!("the body did not parse");
			};

			assert_eq!(body.next, None);
		}

		let anonymous = without(
			&AUTHENTICATION.replace("\"c2ln\",", "\"c2ln\""),
			"\"userHandle\": \"dXNlcg\"",
		);
		let Some(body) = AuthenticationBody::parse(anonymous.as_bytes()) else {
			panic!("the body did not parse");
		};

		assert_eq!(body.response.response.user_handle, None);
	}

	#[test]
	fn refuses_a_sign_in_answer_of_another_shape() {
		let long = "A".repeat(ENCODED_MAX + 1);
		let refused = [
			"{}",
			&AUTHENTICATION.replace("\"/settings/account\"", "7"),
			&AUTHENTICATION.replace("\"public-key\"", "\"password\""),
			&AUTHENTICATION.replace("c2ln", &long),
			&AUTHENTICATION.replace("dXNlcg", &long),
			&without(AUTHENTICATION, "\"authenticatorData\": \"ZGF0YQ\","),
			// What adding a passkey posts is no sign-in
			REGISTRATION,
		];

		for body in refused {
			assert!(
				AuthenticationBody::parse(body.as_bytes()).is_none(),
				"{}",
				&body[..body.len().min(200)]
			);
		}
	}
}
