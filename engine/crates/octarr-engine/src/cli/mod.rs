//! The command line: `octarr` serves, and a few words ask it for something else.
//!
//! The remote commands ([`Query`]) ask a running octarr over its HTTP API with an API token
//! ([`remote`]) and print what it answered ([`render`]).

pub mod remote;
pub mod render;

use std::fmt;

use octarr_core::auth::tokens::PREFIX;
use octarr_core::config::Launch;

pub const USAGE: &str = "\
Usage: octarr [COMMAND]

Without a command, octarr serves: it listens, runs the web process and proxies to it.

Commands:
  healthcheck       Ask the running engine for /healthz over loopback; exits 0 when it answers 200
  config check      Check the OCTARR_* settings and the config directory; prints the apps with
                    every secret masked, or every problem and exits 1
  dev               Serve with a development server (astro dev) as the web process, on loopback
  dev config check  Check the OCTARR_* settings for `octarr dev`

Ask a running octarr over its API, with an API token:
  status            The services, the apps and the healer's counts
  incidents         The healer's open incidents
  decisions         The decisions waiting for an answer
  actions           The action ledger, newest first; --limit N (1 to 500) rows
  timeline          Each request on its way from requested to playable
  space             What can be deleted to free space, and why
  explain <item>    Why an item is where it is
  completeness      How much of what is wanted is in the library

  These read OCTARR_URL (where octarr is, e.g. https://octarr.example.test) and OCTARR_TOKEN (an
  API token with the read scope), and never the config directory. After the command:
    --url <url>      Instead of OCTARR_URL
    --token <token>  Instead of OCTARR_TOKEN
    --json           Print the API's JSON instead of a table

  Exit codes: 0 done; 1 the API failed or answered something unreadable; 2 a usage error;
  3 cannot connect, no answer in time, or a bad URL; 4 the token was refused (401 or 403);
  5 not found: this octarr does not offer that yet, or has no such item (404).

Options:
  -V, --version  Print the version
  -h, --help     Print this help
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
	Serve(Launch),
	Healthcheck,
	ConfigCheck(Launch),
	/// A question for a running octarr.
	Remote(Remote),
	Version,
	Help,
	/// A remote command whose words don't fit: why, naming no value that was given.
	Misused(String),
	/// Not a command; the words as given, with anything that may be a token taken out.
	Unknown(String),
}

/// A question for a running octarr, and how to reach it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
	pub query: Query,
	pub options: Options,
}

/// What a remote command asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Query {
	Status,
	Incidents,
	Decisions,
	Actions { limit: Option<u32> },
	Timeline,
	Space,
	Explain { item: String },
	Completeness,
}

impl Query {
	/// The command's word, for messages.
	#[must_use]
	pub const fn name(&self) -> &'static str {
		match self {
			Self::Status => "status",
			Self::Incidents => "incidents",
			Self::Decisions => "decisions",
			Self::Actions { .. } => "actions",
			Self::Timeline => "timeline",
			Self::Space => "space",
			Self::Explain { .. } => "explain",
			Self::Completeness => "completeness",
		}
	}
}

/// The flags of a remote command.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Options {
	pub url: Option<String>,
	pub token: Option<String>,
	pub json: bool,
}

// A token never reaches a debug string
impl fmt::Debug for Options {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Options")
			.field("url", &self.url.as_ref().map(|_| "[given]"))
			.field("token", &self.token.as_ref().map(|_| "[redacted]"))
			.field("json", &self.json)
			.finish()
	}
}

/// The most rows `actions --limit` may ask for: as many as the ledger lists at once.
pub const LIMIT_MAX: u32 = 500;

/// Reads the arguments after the program's name.
pub fn parse(arguments: impl IntoIterator<Item = String>) -> Command {
	let arguments: Vec<String> = arguments.into_iter().collect();
	let words: Vec<&str> = arguments.iter().map(String::as_str).collect();

	match words.as_slice() {
		[] => Command::Serve(Launch::Serve),
		["dev"] => Command::Serve(Launch::Dev),
		["healthcheck"] => Command::Healthcheck,
		["config", "check"] => Command::ConfigCheck(Launch::Serve),
		["dev", "config", "check"] => Command::ConfigCheck(Launch::Dev),
		["--version" | "-V"] => Command::Version,
		["--help" | "-h"] => Command::Help,
		[name, rest @ ..] => match remote(name, rest) {
			Some(command) => command,
			None => Command::Unknown(shown(&words)),
		},
	}
}

/// A remote command, or `None` when `name` is none.
fn remote(name: &str, rest: &[&str]) -> Option<Command> {
	let query = match name {
		"status" => Query::Status,
		"incidents" => Query::Incidents,
		"decisions" => Query::Decisions,
		"actions" => Query::Actions { limit: None },
		"timeline" => Query::Timeline,
		"space" => Query::Space,
		"explain" => Query::Explain {
			item: String::new(),
		},
		"completeness" => Query::Completeness,
		_ => return None,
	};

	Some(match flags(query, rest) {
		Ok(Some(remote)) => Command::Remote(remote),
		Ok(None) => Command::Help,
		Err(problem) => Command::Misused(problem),
	})
}

/// The words after a remote command's name: its flags, anywhere, and the item of `explain`.
/// `Ok(None)` asks for the help.
fn flags(mut query: Query, rest: &[&str]) -> Result<Option<Remote>, String> {
	let name = query.name();
	let mut options = Options::default();
	let mut item: Option<String> = None;
	let mut limit: Option<u32> = None;
	let mut words = rest.iter();

	while let Some(word) = words.next() {
		let (flag, inline) = match word.split_once('=') {
			Some((flag, value)) if flag.starts_with("--") => (flag, Some(value)),
			_ => (*word, None),
		};
		let mut value = |what: &str| -> Result<String, String> {
			match inline {
				Some(value) => Ok(value.to_owned()),
				None => match words.next() {
					Some(value) if !value.starts_with("--") => Ok((*value).to_owned()),
					_ => Err(format!("{flag} needs {what}")),
				},
			}
		};

		match flag {
			"--json" if inline.is_none() => options.json = true,
			"--help" | "-h" if inline.is_none() => return Ok(None),
			"--url" => once(&mut options.url, value("a URL")?, flag)?,
			"--token" => once(&mut options.token, value("a token")?, flag)?,
			"--limit" if matches!(query, Query::Actions { .. }) => {
				let text = value("a number")?;
				let parsed = text
					.parse::<u32>()
					.ok()
					.filter(|limit| (1..=LIMIT_MAX).contains(limit))
					.ok_or_else(|| format!("--limit takes a number from 1 to {LIMIT_MAX}"))?;
				if limit.replace(parsed).is_some() {
					return Err("--limit is given twice".to_owned());
				}
			}
			flag if flag.starts_with('-') && flag.len() > 1 => {
				return Err(format!("octarr {name} has no option {}", shown(&[flag])));
			}
			_ if matches!(query, Query::Explain { .. }) && item.is_none() => {
				item = Some((*word).to_owned());
			}
			_ => return Err(format!("octarr {name} takes no other argument")),
		}
	}

	match &mut query {
		Query::Explain { item: wanted } => match item.filter(|item| !item.trim().is_empty()) {
			Some(item) => *wanted = item,
			None => return Err("octarr explain needs an item".to_owned()),
		},
		Query::Actions { limit: wanted } => *wanted = limit,
		_ => {}
	}

	Ok(Some(Remote { query, options }))
}

/// Sets a flag's value the first time it is given.
fn once(slot: &mut Option<String>, value: String, flag: &str) -> Result<(), String> {
	if slot.replace(value).is_some() {
		return Err(format!("{flag} is given twice"));
	}

	Ok(())
}

/// Words to show in a message: the value after `--token`, and any word that may be a token or
/// carry one, taken out.
fn shown(words: &[&str]) -> String {
	let mut after_token = false;

	words
		.iter()
		.map(|word| {
			let secret = after_token || word.contains(PREFIX) || word.starts_with("--token=");
			after_token = *word == "--token";

			if secret { "[redacted]" } else { word }
		})
		.collect::<Vec<_>>()
		.join(" ")
}

#[cfg(test)]
mod tests {
	use super::*;

	fn parsed(words: &[&str]) -> Command {
		parse(words.iter().map(|word| (*word).to_owned()))
	}

	#[test]
	fn serves_without_a_command() {
		assert_eq!(parsed(&[]), Command::Serve(Launch::Serve));
	}

	#[test]
	fn develops_only_when_told_on_the_command_line() {
		assert_eq!(parsed(&["dev"]), Command::Serve(Launch::Dev));
		assert_eq!(
			parsed(&["dev", "config", "check"]),
			Command::ConfigCheck(Launch::Dev)
		);
		assert_eq!(
			parsed(&["dev", "healthcheck"]),
			Command::Unknown("dev healthcheck".to_owned())
		);
	}

	#[test]
	fn knows_its_commands_and_options() {
		assert_eq!(parsed(&["healthcheck"]), Command::Healthcheck);
		assert_eq!(
			parsed(&["config", "check"]),
			Command::ConfigCheck(Launch::Serve)
		);
		assert_eq!(parsed(&["--version"]), Command::Version);
		assert_eq!(parsed(&["-V"]), Command::Version);
		assert_eq!(parsed(&["--help"]), Command::Help);
		assert_eq!(parsed(&["-h"]), Command::Help);
	}

	#[test]
	fn refuses_anything_else_whole() {
		assert_eq!(parsed(&["config"]), Command::Unknown("config".to_owned()));
		assert_eq!(
			parsed(&["config", "check", "now"]),
			Command::Unknown("config check now".to_owned())
		);
		assert_eq!(parsed(&["serve"]), Command::Unknown("serve".to_owned()));
		assert_eq!(
			parsed(&["healthcheck", "--version"]),
			Command::Unknown("healthcheck --version".to_owned())
		);
	}

	fn remote(query: Query, options: Options) -> Command {
		Command::Remote(Remote { query, options })
	}

	#[test]
	fn knows_the_remote_commands() {
		for (word, query) in [
			("status", Query::Status),
			("incidents", Query::Incidents),
			("decisions", Query::Decisions),
			("actions", Query::Actions { limit: None }),
			("timeline", Query::Timeline),
			("space", Query::Space),
			("completeness", Query::Completeness),
		] {
			assert_eq!(parsed(&[word]), remote(query, Options::default()));
		}
		assert_eq!(
			parsed(&["explain", "tv:41"]),
			remote(
				Query::Explain {
					item: "tv:41".to_owned()
				},
				Options::default()
			)
		);
	}

	#[test]
	fn takes_flags_anywhere_after_the_command() {
		let expected = remote(
			Query::Explain {
				item: "movie:7".to_owned(),
			},
			Options {
				url: Some("https://octarr.example.test".to_owned()),
				token: Some("oct_example".to_owned()),
				json: true,
			},
		);

		assert_eq!(
			parsed(&[
				"explain",
				"--json",
				"movie:7",
				"--url",
				"https://octarr.example.test",
				"--token=oct_example"
			]),
			expected
		);
		assert_eq!(
			parsed(&[
				"explain",
				"--token",
				"oct_example",
				"--url=https://octarr.example.test",
				"movie:7",
				"--json"
			]),
			expected
		);
		assert_eq!(parsed(&["status", "--help"]), Command::Help);
	}

	#[test]
	fn validates_the_limit() {
		assert_eq!(
			parsed(&["actions", "--json", "--limit", "25"]),
			remote(
				Query::Actions { limit: Some(25) },
				Options {
					json: true,
					..Options::default()
				}
			)
		);
		assert_eq!(
			parsed(&["actions", "--limit=500"]),
			remote(Query::Actions { limit: Some(500) }, Options::default())
		);

		for words in [
			&["actions", "--limit", "0"][..],
			&["actions", "--limit", "501"],
			&["actions", "--limit", "-3"],
			&["actions", "--limit", "many"],
			&["actions", "--limit"],
			&["actions", "--limit", "5", "--limit", "6"],
		] {
			assert!(
				matches!(parsed(words), Command::Misused(_)),
				"{words:?} was taken"
			);
		}
		assert_eq!(
			parsed(&["status", "--limit", "5"]),
			Command::Misused("octarr status has no option --limit".to_owned())
		);
	}

	#[test]
	fn refuses_a_remote_command_whole_over_one_wrong_word() {
		for words in [
			&["status", "--jsn"][..],
			&["status", "extra"],
			&["incidents", "--json", "-x"],
			&["explain"],
			&["explain", "a", "b"],
			&["decisions", "--url"],
			&["decisions", "--url", "--json"],
			&["space", "--url", "a", "--url", "b"],
			&["timeline", "--json=yes"],
		] {
			assert!(
				matches!(parsed(words), Command::Misused(_)),
				"{words:?} was taken"
			);
		}
	}

	#[test]
	fn never_repeats_a_token_it_was_given() {
		let token = "oct_0123456789abcdef_secret";

		let Command::Misused(problem) = parsed(&["status", &format!("--tokn={token}")]) else {
			panic!("taken");
		};
		assert!(!problem.contains("secret"));

		let Command::Unknown(words) = parsed(&["--token", token, "status"]) else {
			panic!("taken");
		};
		assert_eq!(words, "--token [redacted] status");

		let Command::Remote(remote) = parsed(&["status", "--token", token]) else {
			panic!("refused");
		};
		assert!(!format!("{remote:?}").contains("secret"));
	}
}
