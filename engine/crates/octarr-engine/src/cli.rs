//! The command line: `octarr` serves, and a few words ask it for something else.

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

Options:
  -V, --version  Print the version
  -h, --help     Print this help
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
	Serve(Launch),
	Healthcheck,
	ConfigCheck(Launch),
	Version,
	Help,
	/// Not a command; the words as given.
	Unknown(String),
}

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
		_ => Command::Unknown(arguments.join(" ")),
	}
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
}
