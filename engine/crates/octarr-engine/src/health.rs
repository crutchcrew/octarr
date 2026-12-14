//! `octarr healthcheck`: asks the running engine for `/healthz` over loopback. It is the
//! container's health check, so the image needs no curl or wget for it.

use std::time::Duration;

use bytes::Bytes;
use http::{Request, StatusCode, header};
use http_body_util::Empty;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;

/// A health check that takes longer than this has its answer: not healthy.
const DEADLINE: Duration = Duration::from_secs(3);

/// `Ok` when the engine at `authority` (`host:port`) answers `/healthz` with 200 in time. `Err`
/// says what happened instead.
pub async fn check(authority: &str) -> Result<(), String> {
	let exchange = async {
		let stream = TcpStream::connect(authority)
			.await
			.map_err(|error| format!("cannot connect to {authority}: {error}"))?;
		let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
			.await
			.map_err(|error| error.to_string())?;
		let connection = tokio::spawn(connection);

		let request = Request::get("/healthz")
			.header(header::HOST, authority)
			.header(header::CONNECTION, "close")
			.body(Empty::<Bytes>::new())
			.map_err(|error| error.to_string())?;
		let answer = sender.send_request(request).await;
		connection.abort();

		match answer.map(|response| response.status()) {
			Ok(StatusCode::OK) => Ok(()),
			Ok(status) => Err(format!("{authority} answered /healthz with {status}")),
			Err(error) => Err(format!("no answer from {authority}: {error}")),
		}
	};

	tokio::time::timeout(DEADLINE, exchange)
		.await
		.map_err(|_| format!("no answer from {authority} in {} s", DEADLINE.as_secs()))?
}
