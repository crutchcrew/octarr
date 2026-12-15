//! Transmission's RPC: one `POST` per call, in the JSON-RPC 2.0 form.
//!
//! Checked against `docs/rpc-spec.md` and `libtransmission/rpc-server.cc` and `rpcimpl.cc` of
//! Transmission 4.1.5.
//!
//! Every call is a `POST`, so the method of the HTTP request says nothing about what it does.
//! Here the RPC method decides: [`Rpc::read`] takes only the methods the daemon's own table marks
//! as free of side effects and refuses any other before it is sent, and everything else goes
//! through [`Rpc::write`], which needs the permit.
//!
//! The daemon protects itself from other sites' pages with a session id. A request without the
//! current one is answered 409 with the id in a header and is not carried out, so it is safe to
//! send the same request again with it. The id changes every hour.

use std::sync::{Arc, Mutex};

use octarr_core::actions::WriteSpend;
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde_json::{Value, json};

use crate::Instant;
use crate::http::{Client, Error, Method, Request, StatusCode, or_default};
use crate::sync::lock;

/// The path of the RPC under the daemon's address. `rpc-url` in the daemon's settings can move
/// it. A daemon set up that way is not reached.
const PATH: &str = "/transmission/rpc";

/// The header the session id travels in, both ways.
const SESSION_HEADER: &str = "x-transmission-session-id";

/// The methods that change nothing: the ones `rpcimpl.cc` registers with `has_side_effects` set
/// to false, less `group_get`, which no call here uses.
const READS: [&str; 5] = [
	"free_space",
	"port_test",
	"session_get",
	"session_stats",
	"torrent_get",
];

/// The id of every request. An answer comes back on the connection of its request, so there is
/// nothing to tell apart. It is there because a request without one is a notification, which the
/// daemon does not answer.
const REQUEST_ID: u64 = 1;

/// The status a failed call is reported with. The daemon answers 200 either way.
const REFUSED: u16 = 400;

/// What a daemon that does not speak JSON-RPC 2.0 is reported as.
pub(super) const NOT_JSON_RPC: &str =
	"the answer is not JSON-RPC 2.0, which Transmission speaks from 4.1";

/// Whether `method` is one that changes nothing.
fn is_read(method: &str) -> bool {
	READS.contains(&method)
}

/// The start of an answer: enough to tell a result from an error, and either from the answer of a
/// daemon from before 4.1.
#[derive(Deserialize)]
struct Head {
	#[serde(default)]
	jsonrpc: Option<Value>,
	#[serde(default)]
	error: Option<Fault>,
}

#[derive(Deserialize)]
struct Body<T> {
	result: T,
}

/// The error of a call.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Fault {
	code: i64,
	#[serde(deserialize_with = "or_default")]
	message: String,
	#[serde(deserialize_with = "or_default")]
	data: FaultData,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct FaultData {
	#[serde(deserialize_with = "or_default")]
	error_string: String,
}

/// An answer in the form of before 4.1: `result` is the word `success` or what went wrong.
#[derive(Deserialize)]
struct OldAnswer {
	#[serde(default, deserialize_with = "or_default")]
	result: String,
	#[serde(default, deserialize_with = "or_default")]
	arguments: OldSession,
}

/// What a daemon says about itself in the form of before 4.1.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct OldSession {
	/// Such as `4.0.6 (38c164933e)`.
	#[serde(deserialize_with = "or_default")]
	pub(super) version: String,
	/// The number that counted RPC versions before they were written as three.
	#[serde(rename = "rpc-version", deserialize_with = "or_default")]
	pub(super) rpc_version: i64,
	/// Such as `5.3.0`. Empty before 4.0.
	#[serde(rename = "rpc-version-semver", deserialize_with = "or_default")]
	pub(super) rpc_version_semver: String,
}

fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, Error> {
	serde_json::from_slice(body).map_err(|error| Error::Decode(error.to_string()))
}

/// The result of a JSON-RPC answer, or its error as an [`Error::Status`].
fn result_of<T: DeserializeOwned>(body: &[u8]) -> Result<T, Error> {
	let head: Head = decode(body)?;

	if head.jsonrpc.as_ref().and_then(Value::as_str) != Some("2.0") {
		return Err(Error::Decode(NOT_JSON_RPC.to_owned()));
	}

	if let Some(fault) = head.error {
		let mut text = format!("RPC error {}", fault.code);

		for part in [fault.message, fault.data.error_string] {
			if !part.is_empty() {
				text.push_str(": ");
				text.push_str(&part);
			}
		}

		return Err(Error::Status {
			code: REFUSED,
			body: text,
		});
	}

	Ok(decode::<Body<T>>(body)?.result)
}

/// How one exchange ended.
enum Step<T> {
	/// The daemon answered the call.
	Done(T),
	/// The daemon asked for this session id and did not carry the call out.
	Session(String),
}

/// One daemon's RPC. Cheap to clone, and clones share the session id.
#[derive(Debug, Clone)]
pub(super) struct Rpc {
	client: Client,
	session: Arc<Mutex<Option<String>>>,
}

impl Rpc {
	pub(super) fn new(client: &Client) -> Self {
		Self {
			client: client.clone(),
			session: Arc::new(Mutex::new(None)),
		}
	}

	/// The HTTP client the calls go through.
	pub(super) const fn client(&self) -> &Client {
		&self.client
	}

	/// Calls a method that changes nothing. Any other method is refused before it is sent: this
	/// is what keeps a call that changes something from being classed as a read.
	pub(super) async fn read<T: DeserializeOwned>(
		&self,
		method: &'static str,
		params: Value,
		deadline: Instant,
	) -> Result<T, Error> {
		if !is_read(method) {
			return Err(Error::Invalid(
				"only a Transmission method without side effects is sent as a read",
			));
		}

		let body =
			json!({ "jsonrpc": "2.0", "method": method, "params": params, "id": REQUEST_ID });

		self.exchange(
			|| Ok(Request::read(Method::POST, PATH)),
			&body,
			deadline,
			result_of,
		)
		.await
	}

	/// Calls a method that can change something. `spend` takes one request's spend from the
	/// action's permit, for each request sent.
	///
	/// The session id is asked for with a read first when none is known, so a write is not the
	/// request that finds it out. A write that meets an id that ran out is still sent twice, on a
	/// spend each: the first is answered 409 and not carried out, and both are counted as writes.
	/// A permit with one request left refuses the second.
	pub(super) async fn write(
		&self,
		spend: impl Fn() -> Result<WriteSpend, Error>,
		method: &'static str,
		params: Value,
		deadline: Instant,
	) -> Result<Value, Error> {
		if lock(&self.session).is_none() {
			let fields = json!({ "fields": ["rpc_version"] });

			self.read::<IgnoredAny>("session_get", fields, deadline)
				.await?;
		}

		let body =
			json!({ "jsonrpc": "2.0", "method": method, "params": params, "id": REQUEST_ID });

		self.exchange(
			|| Ok(Request::write(spend()?, Method::POST, PATH)),
			&body,
			deadline,
			result_of,
		)
		.await
	}

	/// Asks a daemon what it is in the form of before 4.1, which every 4.x still answers. Only
	/// the contract probe uses it, to name the version of a daemon that lacks JSON-RPC 2.0.
	/// `session-get` is the old name of `session_get` and changes nothing.
	pub(super) async fn old_session(&self, deadline: Instant) -> Result<OldSession, Error> {
		let body = json!({ "method": "session-get" });

		self.exchange(
			|| Ok(Request::read(Method::POST, PATH)),
			&body,
			deadline,
			|body| {
				let answer: OldAnswer = decode(body)?;

				if answer.result == "success" {
					Ok(answer.arguments)
				} else {
					Err(Error::Status {
						code: REFUSED,
						body: answer.result,
					})
				}
			},
		)
		.await
	}

	/// Sends `body` with the session id, and once more when the daemon names another id. It never
	/// sends a third time: a daemon that refuses the id it has just named would be asked forever.
	async fn exchange<T>(
		&self,
		request: impl Fn() -> Result<Request, Error>,
		body: &Value,
		deadline: Instant,
		read: impl Fn(&[u8]) -> Result<T, Error>,
	) -> Result<T, Error> {
		let mut retried = false;

		loop {
			let mut request = request()?
				.json(body)
				.accept(StatusCode::CONFLICT)
				.keep_header(SESSION_HEADER);

			if let Some(id) = lock(&self.session).clone() {
				request = request.header(SESSION_HEADER, id);
			}

			// Decided inside the request, so that what the audit counts is how the call ended
			let step = self
				.client
				.run(request, deadline, |response| {
					if response.status != StatusCode::CONFLICT {
						return read(&response.body).map(Step::Done);
					}

					// The page of the 409 holds the session id, so it is not kept as the error's text
					match response.header(SESSION_HEADER) {
						Some(_) if retried => Err(Error::Status {
							code: StatusCode::CONFLICT.as_u16(),
							body: "the daemon refused the session id it had just named".to_owned(),
						}),
						Some(id) => Ok(Step::Session(id.to_owned())),
						None => Err(Error::Status {
							code: StatusCode::CONFLICT.as_u16(),
							body: "a 409 that names no session id".to_owned(),
						}),
					}
				})
				.await?;

			match step {
				Step::Done(value) => return Ok(value),
				Step::Session(id) => {
					*lock(&self.session) = Some(id);
					retried = true;
				}
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn classes_each_method_by_what_it_does() {
		let reads = [
			"torrent_get",
			"session_get",
			"session_stats",
			"free_space",
			"port_test",
		];
		let writes = [
			"torrent_start",
			"torrent_start_now",
			"torrent_stop",
			"torrent_verify",
			"torrent_remove",
			"torrent_set",
			"torrent_set_location",
			"torrent_add",
			"torrent_reannounce",
			"torrent_rename_path",
			"queue_move_top",
			"queue_move_up",
			"queue_move_down",
			"queue_move_bottom",
			"session_set",
			"session_close",
			"blocklist_update",
			"group_set",
			// The names of before 4.1 are not on the list either: nothing is read by them
			"torrent-get",
			"session-get",
			"",
		];

		let read: Vec<&str> = reads.into_iter().filter(|method| is_read(method)).collect();
		let written: Vec<&str> = writes
			.into_iter()
			.filter(|method| is_read(method))
			.collect();

		assert_eq!(read, reads);
		assert_eq!(written, Vec::<&str>::new());
	}

	#[test]
	fn reads_a_result() -> Result<(), Error> {
		let body = br#"{"jsonrpc":"2.0","result":{"version":"4.1.5 (004527f8d1)"},"id":1}"#;

		let result: Value = result_of(body)?;

		assert_eq!(result, json!({ "version": "4.1.5 (004527f8d1)" }));
		Ok(())
	}

	#[test]
	fn an_error_of_the_call_is_a_status() {
		let body = br#"{"jsonrpc":"2.0","error":{"code":3,"message":"path is not absolute","data":{"error_string":"download directory path is not absolute"}},"id":1}"#;
		let bare =
			br#"{"jsonrpc":"2.0","error":{"code":-32601,"message":"Method not found"},"id":1}"#;

		let error = result_of::<Value>(body);
		let unknown = result_of::<Value>(bare);

		assert_eq!(
			error,
			Err(Error::Status {
				code: 400,
				body: "RPC error 3: path is not absolute: download directory path is not absolute"
					.to_owned(),
			})
		);
		assert_eq!(
			unknown,
			Err(Error::Status {
				code: 400,
				body: "RPC error -32601: Method not found".to_owned(),
			})
		);
	}

	#[test]
	fn an_answer_of_before_json_rpc_is_named() {
		let old = br#"{"arguments":{},"result":"method name not recognized"}"#;
		let other = br#"{"jsonrpc":"1.0","result":{}}"#;

		let unrecognized = result_of::<Value>(old);
		let wrong = result_of::<Value>(other);

		assert_eq!(unrecognized, Err(Error::Decode(NOT_JSON_RPC.to_owned())));
		assert_eq!(wrong, Err(Error::Decode(NOT_JSON_RPC.to_owned())));
	}
}
