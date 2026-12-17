use axum::Router;
use axum::http::{HeaderName, StatusCode};
use axum::routing::get;

use super::*;

/// A server on this machine that answers as three apps would, and as something else on `/`.
async fn stack() -> Result<u16, std::io::Error> {
	let routes = Router::new()
		.route("/ping", get(|| async { "{\"status\":\"OK\"}" }))
		.route(
			"/System/Info/Public",
			get(|| async { "{\"ProductName\":\"Jellyfin Server\"}" }),
		)
		.route(
			"/transmission/rpc",
			get(|| async {
				(
					StatusCode::CONFLICT,
					[(HeaderName::from_static("x-transmission-session-id"), "abc")],
				)
			}),
		)
		// A status page that is none of the apps, and a mark behind a failure
		.route("/", get(|| async { "<title>Some dashboard</title>" }))
		.route(
			"/api/v1/status",
			get(|| async { (StatusCode::UNAUTHORIZED, "{\"commitTag\":\"x\"}") }),
		);
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
	let port = listener.local_addr()?.port();

	tokio::spawn(async move {
		let _ = axum::serve(listener, routes).await;
	});

	Ok(port)
}

#[tokio::test]
async fn finds_the_apps_that_answer_as_themselves_and_no_other()
-> Result<(), Box<dyn std::error::Error>> {
	let port = stack().await?;
	let discoverer = Discoverer::new()?;

	let found = discoverer
		.look_at(&["127.0.0.1".to_owned()], Some(port))
		.await;
	let kinds: Vec<Kind> = found.iter().map(|found| found.kind).collect();

	// The three that share `/ping` are told apart by their ports alone, and here all share one
	assert_eq!(
		kinds,
		[
			Kind::Jellyfin,
			Kind::Prowlarr,
			Kind::Radarr,
			Kind::Sonarr,
			Kind::Transmission
		]
	);
	assert!(
		found
			.iter()
			.all(|found| found.url == format!("http://127.0.0.1:{port}"))
	);
	Ok(())
}

#[tokio::test]
async fn a_host_that_answers_nothing_is_no_app() -> Result<(), Box<dyn std::error::Error>> {
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
	let port = listener.local_addr()?.port();
	drop(listener);

	let found = Discoverer::new()?
		.look_at(&["127.0.0.1".to_owned()], Some(port))
		.await;

	assert_eq!(found, []);
	Ok(())
}

#[test]
fn asks_the_named_host_first_then_the_known_ones_once_each() {
	let asked = hosts(
		Some("NAS.local"),
		[
			"http://media.example:8989",
			"https://media.example/radarr",
			"http://sonarr:8989",
		],
	);

	assert_eq!(
		asked[..4],
		["nas.local", "media.example", "sonarr", "localhost"]
	);
	assert_eq!(asked.iter().filter(|host| *host == "sonarr").count(), 1);
	assert!(asked.contains(&"jellyseerr".to_owned()));
	assert!(asked.len() <= MAX_HOSTS);
}

#[test]
fn a_host_is_a_name_or_an_address_and_nothing_else() {
	let good = ["nas.local", "192.168.1.20", "sonarr", "my-host"];
	let bad = [
		"",
		"http://nas.local",
		"nas.local/path",
		"nas.local:8989",
		"user@nas.local",
		"nas local",
		"-nas",
		"nas.",
		"[::1]",
		"nas.local?x=1",
	];

	assert!(good.into_iter().all(is_host));
	assert!(!bad.into_iter().any(is_host));
}

#[test]
fn every_kind_has_a_port_to_be_looked_for_at() {
	assert_eq!(usual_port(Kind::Sonarr), 8989);
	assert_eq!(usual_port(Kind::Radarr), 7878);
	assert!(Kind::ALL.into_iter().all(|kind| usual_port(kind) > 0));
}
