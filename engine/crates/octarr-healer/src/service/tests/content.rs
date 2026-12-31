//! Poster forwarding through the service mount, including untrusted app responses.

use super::*;

#[tokio::test]
async fn content_poster_forwards_only_known_apps_and_raster_images() -> TestResult {
	let rig = Rig::start("content-poster").await?;
	rig.with_sonarr()?;
	for (path, code) in [
		("/api/v1/healer/poster/sonarr/series/1", 200),
		("/api/v1/healer/poster/sonarr/series/999", 404),
		("/api/v1/healer/poster/unknown/series/1", 404),
		("/api/v1/healer/poster/sonarr/movie/1", 404),
		("/api/v1/healer/poster/sonarr/series/no-id", 404),
	] {
		let response = rig
			.router
			.clone()
			.oneshot(Request::get(path).body(Body::empty())?)
			.await?;
		assert_eq!(response.status().as_u16(), code, "{path}");
		if code == 200 {
			assert_eq!(response.headers()["content-type"], "image/png");
			assert_eq!(
				response.headers()["cache-control"],
				"private, max-age=86400"
			);
			assert_eq!(response.headers()["x-content-type-options"], "nosniff");
			let bytes = to_bytes(response.into_body(), 1 << 20).await?;
			assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
		} else {
			assert_eq!(response.headers()["cache-control"], "no-store");
		}
	}
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
	let url = format!("http://{}", listener.local_addr()?);
	let server = tokio::spawn(async move {
		axum::serve(
			listener,
			Router::new().fallback(|| async {
				(
					[("content-type", "image/svg+xml")],
					"<svg xmlns='http://www.w3.org/2000/svg'><script/></svg>",
				)
			}),
		)
		.await
	});
	let connector = Connector::new()?;
	let client = Sonarr::new(
		&connector,
		"sonarr",
		Sonarr::settings(&url, Secret::new(KEY))?,
		Options::default(),
	);
	rig.services.apply(
		&Apps::new().with("sonarr", Arc::new(client)),
		&BTreeSet::new(),
	);
	let (code, body) = rig.get("/api/v1/healer/poster/sonarr/series/1").await?;
	assert_eq!(code, 502);
	assert_eq!(body["error"], "unavailable");
	server.abort();
	rig.db.close().await?;
	Ok(())
}

#[tokio::test]
async fn broken_posters_leave_the_apps_other_reads_alone() -> TestResult {
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
	let url = format!("http://{}", listener.local_addr()?);
	let server = tokio::spawn(async move {
		axum::serve(
			listener,
			Router::new().fallback(|| async { axum::http::StatusCode::FORBIDDEN }),
		)
		.await
	});
	let connector = Connector::new()?;
	let client = Sonarr::new(
		&connector,
		"sonarr",
		Sonarr::settings(&url, Secret::new(KEY))?,
		Options::default(),
	);
	for _ in 0..10 {
		let deadline = Instant::now() + Duration::from_secs(5);
		let refused = client.poster(1, deadline).await;

		// A breaker the refusals had opened would answer in the app's place
		assert!(matches!(
			refused,
			Err(octarr_tentacles::http::Error::Auth { .. })
		));
	}
	server.abort();
	Ok(())
}
