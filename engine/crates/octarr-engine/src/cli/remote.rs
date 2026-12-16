//! The remote commands: one or two `GET`s to a running octarr's `/api/v1/`, with an API token as
//! `Authorization: Bearer`, and what came back printed.
//!
//! Where octarr is and the token come from `--url` and `--token`, or `OCTARR_URL` and
//! `OCTARR_TOKEN`; never from the config directory, which these commands don't read. The token
//! never reaches what they print: a URL with a user name or a password is refused, no message
//! repeats the URL beyond its scheme, host and port, what the server says about a failure is shown
//! only as its `message` or `error` field, cleaned and cut short. The token is taken out of every
//! answer as soon as it is read, before any text of it is cleaned, cut short or written as JSON,
//! so a cut can't leave a piece of it; every line written is searched for it again as well.

use std::io::Write;
use std::time::Duration;

use http::header::{AUTHORIZATION, HeaderValue};
use http::{StatusCode, header};
use reqwest::redirect::Policy;
use serde_json::Value;
use url::Url;

use super::{Options, Query, Remote, render};

/// Done.
pub const EXIT_OK: u8 = 0;
/// The API failed (5xx) or answered something unreadable.
pub const EXIT_FAILED: u8 = 1;
/// The words don't fit, or the URL or the token is missing.
pub const EXIT_USAGE: u8 = 2;
/// Cannot connect, no answer in time, or a URL that is no octarr's.
pub const EXIT_UNREACHABLE: u8 = 3;
/// The token was refused: 401 or 403.
pub const EXIT_UNAUTHORIZED: u8 = 4;
/// 404: this octarr does not offer that yet, or has no such item.
pub const EXIT_NOT_FOUND: u8 = 5;

/// How long one request may take, connecting included.
const TIMEOUT: Duration = Duration::from_secs(15);

/// How long connecting may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The largest answer read. The ledger at its longest is far smaller.
const BODY_MAX: usize = 16 * 1024 * 1024;

/// The longest text of the server's about a failure that is shown, in characters.
const SAID_MAX: usize = 200;

/// What every 404 of a path no route takes says: the route is not there.
const NOTHING_HERE: &str = "There's nothing here.";

/// What a remote command reads from its surroundings: the environment, and the time.
pub struct Surroundings<'a> {
	/// A variable of the environment, when set.
	pub env: &'a dyn Fn(&str) -> Option<String>,
	/// Now, in Unix milliseconds, for "5m ago".
	pub now: i64,
}

/// A command that could not be answered, and the exit code that says why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
	pub code: u8,
	pub message: String,
}

impl Failure {
	fn new(code: u8, message: impl Into<String>) -> Self {
		Self {
			code,
			message: message.into(),
		}
	}
}

/// Runs a remote command: what it prints goes to `out`, why it failed to `err`. Returns the exit
/// code.
pub async fn run(
	remote: Remote,
	surroundings: &Surroundings<'_>,
	out: &mut dyn Write,
	err: &mut dyn Write,
) -> u8 {
	let name = remote.query.name();
	let token = given(
		remote.options.token.as_deref(),
		surroundings,
		"OCTARR_TOKEN",
	);
	let redact = |text: &str| match token.as_deref() {
		Some(token) if !token.is_empty() => text.replace(token, "[redacted]"),
		_ => text.to_owned(),
	};

	let result = match connect(&remote.options, surroundings) {
		Ok(api) => answer(&api, &remote, surroundings.now).await,
		Err(failure) => Err(failure),
	};

	match result {
		Ok(text) => match out.write_all(redact(&text).as_bytes()) {
			Ok(()) => EXIT_OK,
			Err(_) => EXIT_FAILED,
		},
		Err(failure) => {
			let _ =
				err.write_all(redact(&format!("octarr {name}: {}\n", failure.message)).as_bytes());
			failure.code
		}
	}
}

/// A flag's value, or else the environment's; empty counts as not given.
fn given(flag: Option<&str>, surroundings: &Surroundings<'_>, variable: &str) -> Option<String> {
	flag.map(str::to_owned)
		.or_else(|| (surroundings.env)(variable))
		.map(|value| value.trim().to_owned())
		.filter(|value| !value.is_empty())
}

/// A running octarr's API, as one client reaches it.
pub struct Api {
	http: reqwest::Client,
	/// Where octarr is: its scheme, host, port and path, ending in `/`.
	base: Url,
	authorization: HeaderValue,
	/// Taken out of every answer before any of it is shown.
	token: String,
}

/// The client for `options`, or why there is none.
fn connect(options: &Options, surroundings: &Surroundings<'_>) -> Result<Api, Failure> {
	let url = given(options.url.as_deref(), surroundings, "OCTARR_URL").ok_or_else(|| {
		Failure::new(
			EXIT_USAGE,
			"where is octarr? Set OCTARR_URL or pass --url <url>",
		)
	})?;
	let token = given(options.token.as_deref(), surroundings, "OCTARR_TOKEN").ok_or_else(|| {
		Failure::new(
			EXIT_USAGE,
			"no API token: set OCTARR_TOKEN or pass --token <token>",
		)
	})?;
	let base = base(&url)?;
	let mut authorization = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
		Failure::new(
			EXIT_USAGE,
			"the token holds characters a header can't carry",
		)
	})?;
	authorization.set_sensitive(true);

	let http = reqwest::Client::builder()
		// A redirect could carry the token elsewhere; octarr's API never sends one
		.redirect(Policy::none())
		.no_proxy()
		.timeout(TIMEOUT)
		.connect_timeout(CONNECT_TIMEOUT)
		.user_agent(concat!("octarr-cli/", env!("CARGO_PKG_VERSION")))
		.build()
		.map_err(|_| Failure::new(EXIT_FAILED, "cannot start an HTTP client"))?;

	Ok(Api {
		http,
		base,
		authorization,
		token,
	})
}

/// Where octarr is, from a URL: `http` or `https`, a host, no user name or password. The query
/// and the fragment are dropped, and the path ends in `/` so the API's paths go under it. No
/// message repeats the URL: it may hold what it shouldn't.
pub fn base(text: &str) -> Result<Url, Failure> {
	let mut url = Url::parse(text.trim()).map_err(|_| {
		Failure::new(
			EXIT_UNREACHABLE,
			"the URL is not one: give it as http(s)://host[:port]",
		)
	})?;

	if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
		return Err(Failure::new(
			EXIT_UNREACHABLE,
			"the URL must be http:// or https:// and name a host",
		));
	}

	if !url.username().is_empty() || url.password().is_some() {
		return Err(Failure::new(
			EXIT_UNREACHABLE,
			"the URL carries a user name or a password; give only where octarr is, and the token \
			 with OCTARR_TOKEN or --token",
		));
	}

	url.set_query(None);
	url.set_fragment(None);
	if !url.path().ends_with('/') {
		let path = format!("{}/", url.path());
		url.set_path(&path);
	}

	Ok(url)
}

/// The scheme, host and port of `url`: all a message says of where octarr is.
fn origin(url: &Url) -> String {
	url.origin().ascii_serialization()
}

/// What a remote command prints, or why it can't.
async fn answer(api: &Api, remote: &Remote, now: i64) -> Result<String, Failure> {
	let json = remote.options.json;

	match &remote.query {
		Query::Status => {
			let home = api.get(Endpoint::HOME, &[]).await?;
			// Without the healer, or with it off, the status is still the status
			let healer = api.get(Endpoint::OVERVIEW, &[]).await;

			if json {
				let healer = healer.as_ref().ok().cloned().unwrap_or(Value::Null);
				pretty(&serde_json::json!({ "home": home, "healer": healer }))
			} else {
				let healer = healer.as_ref().map_err(|failure| match failure.code {
					EXIT_UNAUTHORIZED | EXIT_NOT_FOUND | EXIT_FAILED => failure.message.clone(),
					_ => "did not answer".to_owned(),
				});
				Ok(render::status(&home, healer, now))
			}
		}
		Query::Incidents => shown(&api.get(Endpoint::OVERVIEW, &[]).await?, json, |overview| {
			render::incidents(overview, now)
		}),
		Query::Decisions => shown(&api.get(Endpoint::DECISIONS, &[]).await?, json, |answer| {
			render::decisions(answer, now)
		}),
		Query::Actions { limit } => {
			let limit = limit.map(|limit| limit.to_string());
			let query: Vec<(&str, &str)> = limit
				.iter()
				.map(|limit| ("limit", limit.as_str()))
				.collect();
			shown(&api.get(Endpoint::ACTIONS, &query).await?, json, |answer| {
				render::actions(answer, now)
			})
		}
		Query::Timeline => shown(&api.get(Endpoint::TIMELINE, &[]).await?, json, |answer| {
			render::timeline(answer, now)
		}),
		Query::Space => shown(&api.get(Endpoint::SPACE, &[]).await?, json, render::space),
		Query::Explain { item } => shown(
			&api.get(Endpoint::EXPLAIN, &[("item", item.as_str())])
				.await?,
			json,
			render::outline,
		),
		Query::Completeness => shown(
			&api.get(Endpoint::COMPLETENESS, &[]).await?,
			json,
			render::outline,
		),
	}
}

/// The answer as JSON, or as `human` writes it.
fn shown(
	answer: &Value,
	json: bool,
	human: impl FnOnce(&Value) -> String,
) -> Result<String, Failure> {
	if json {
		pretty(answer)
	} else {
		Ok(human(answer))
	}
}

fn pretty(value: &Value) -> Result<String, Failure> {
	serde_json::to_string_pretty(value)
		.map(|mut text| {
			text.push('\n');
			text
		})
		.map_err(|_| Failure::new(EXIT_FAILED, "cannot write the answer as JSON"))
}

/// A path of the API, and what it offers in a sentence's words.
#[derive(Debug, Clone, Copy)]
pub struct Endpoint {
	/// Under the base URL, without the leading `/`.
	pub path: &'static str,
	pub offers: &'static str,
}

impl Endpoint {
	pub const HOME: Self = Self {
		path: "api/v1/core/home",
		offers: "a status summary",
	};
	pub const OVERVIEW: Self = Self {
		path: "api/v1/healer/overview",
		offers: "the healer's overview",
	};
	pub const DECISIONS: Self = Self {
		path: "api/v1/core/decisions",
		offers: "the decision inbox",
	};
	pub const ACTIONS: Self = Self {
		path: "api/v1/core/actions",
		offers: "the action ledger",
	};
	pub const TIMELINE: Self = Self {
		path: "api/v1/healer/timeline",
		offers: "the request timeline",
	};
	pub const SPACE: Self = Self {
		path: "api/v1/healer/space",
		offers: "the space report",
	};
	pub const EXPLAIN: Self = Self {
		path: "api/v1/healer/explain",
		offers: "explanations",
	};
	pub const COMPLETENESS: Self = Self {
		path: "api/v1/healer/completeness",
		offers: "the completeness report",
	};
}

impl Api {
	/// `GET` of `endpoint` with `query`, as JSON.
	async fn get(&self, endpoint: Endpoint, query: &[(&str, &str)]) -> Result<Value, Failure> {
		let mut url = self
			.base
			.join(endpoint.path)
			.map_err(|_| Failure::new(EXIT_UNREACHABLE, "the URL can't take the API's paths"))?;
		if !query.is_empty() {
			url.query_pairs_mut().extend_pairs(query);
		}
		let at = origin(&self.base);

		let mut response = self
			.http
			.get(url)
			.header(AUTHORIZATION, self.authorization.clone())
			.header(header::ACCEPT, "application/json")
			.send()
			.await
			// The error's own text names the URL: it is not shown
			.map_err(|error| {
				if error.is_timeout() {
					Failure::new(EXIT_UNREACHABLE, format!("{at} did not answer in time"))
				} else if error.is_connect() {
					Failure::new(EXIT_UNREACHABLE, format!("cannot connect to {at}"))
				} else {
					Failure::new(EXIT_UNREACHABLE, format!("the request to {at} failed"))
				}
			})?;

		let status = response.status();
		let mut body = Vec::new();
		loop {
			match response.chunk().await {
				Ok(Some(chunk)) if body.len() + chunk.len() <= BODY_MAX => {
					body.extend_from_slice(&chunk);
				}
				Ok(Some(_)) => {
					return Err(Failure::new(EXIT_FAILED, format!("{at} answered too much")));
				}
				Ok(None) => break,
				Err(error) if error.is_timeout() => {
					return Err(Failure::new(
						EXIT_UNREACHABLE,
						format!("{at} did not finish its answer in time"),
					));
				}
				Err(_) => {
					return Err(Failure::new(
						EXIT_FAILED,
						format!("{at} broke off its answer"),
					));
				}
			}
		}

		judged(status, &body, endpoint, &at, &self.token)
	}
}

/// What an answer of `status` with `body` comes to, with `token` taken out of it.
fn judged(
	status: StatusCode,
	body: &[u8],
	endpoint: Endpoint,
	at: &str,
	token: &str,
) -> Result<Value, Failure> {
	let said = said(body, token);
	let with_said = |text: String| match &said {
		Some(said) => format!("{text}: {said}"),
		None => text,
	};

	match status {
		status if status.is_success() => serde_json::from_slice(body)
			.map(|value| redacted(value, token))
			.map_err(|_| {
				Failure::new(
					EXIT_FAILED,
					format!(
						"{at} answered {} with no JSON octarr writes",
						status.as_u16()
					),
				)
			}),
		StatusCode::UNAUTHORIZED => Err(Failure::new(
			EXIT_UNAUTHORIZED,
			with_said(format!(
				"{at} refused the token (401); check OCTARR_TOKEN, and that it was not revoked"
			)),
		)),
		StatusCode::FORBIDDEN => Err(Failure::new(
			EXIT_UNAUTHORIZED,
			with_said(format!("the token may not read {} (403)", endpoint.offers)),
		)),
		StatusCode::NOT_FOUND => Err(Failure::new(
			EXIT_NOT_FOUND,
			match said.as_deref() {
				Some(said) if said != NOTHING_HERE => format!("{said} (404)"),
				_ => format!("this octarr does not offer {} yet (404)", endpoint.offers),
			},
		)),
		status => Err(Failure::new(
			EXIT_FAILED,
			with_said(format!("{at} answered {}", status.as_u16())),
		)),
	}
}

/// What the server said about a failure: the `message` field of its JSON, or else its `error`,
/// cleaned and cut short. Anything else in the body is not shown.
fn said(body: &[u8], token: &str) -> Option<String> {
	let value = redacted(serde_json::from_slice(body).ok()?, token);
	let text = ["message", "error"]
		.into_iter()
		.find_map(|key| value.get(key).and_then(Value::as_str))?;
	let cleaned = render::clean(text, SAID_MAX);

	(!cleaned.trim().is_empty()).then_some(cleaned)
}

/// `value` with `token` taken out of every string and key in it. A string that holds the token
/// only once what [`render::clean`] drops is gone is replaced by that cleaned string, so no
/// later cleaning can put the token back together.
fn redacted(value: Value, token: &str) -> Value {
	let text = |text: String| {
		let kept = render::kept(&text);
		if kept.contains(token) {
			kept.replace(token, "[redacted]")
		} else {
			text
		}
	};

	match value {
		Value::String(string) => Value::String(text(string)),
		Value::Array(items) => Value::Array(
			items
				.into_iter()
				.map(|item| redacted(item, token))
				.collect(),
		),
		Value::Object(fields) => Value::Object(
			fields
				.into_iter()
				.map(|(key, field)| (text(key), redacted(field, token)))
				.collect(),
		),
		scalar => scalar,
	}
}

#[cfg(test)]
mod tests;
