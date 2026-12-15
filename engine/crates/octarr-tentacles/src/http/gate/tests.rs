use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use octarr_mocks::qbittorrent::{self as qmock, QBittorrentState};

use super::*;
use crate::download::{DownloadClient, TransferId};
use crate::http::{Connector, Error, Secret};
use crate::qbittorrent::{self, QBittorrent};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const KEY: &str = "gate-test-key";

/// Lets `left` sends through, and counts each one it is asked about.
struct Allowance {
	left: Mutex<usize>,
	asked: AtomicUsize,
}

impl Gate for Allowance {
	fn admit(&self) -> Result<(), Instant> {
		self.asked.fetch_add(1, Ordering::SeqCst);
		let mut left = self
			.left
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner);

		if *left == 0 {
			return Err(Instant::now() + Duration::from_secs(60));
		}

		*left -= 1;
		Ok(())
	}
}

#[tokio::test]
async fn each_send_asks_the_gate_and_one_it_refuses_never_goes_out() -> TestResult {
	let mock = qmock::start(QBittorrentState::example(KEY)).await?;
	let client = QBittorrent::new(
		&Connector::new()?,
		"torrents",
		QBittorrent::settings(&mock.url(), Secret::new(KEY))?,
		qbittorrent::Options::default(),
	);
	let gate = Arc::new(Allowance {
		left: Mutex::new(2),
		asked: AtomicUsize::new(0),
	});
	let deadline = Instant::now() + Duration::from_secs(10);
	let id = TransferId::new(qmock::hash(1));

	// The list is a load the cache runs on a task of its own: it counts all the same. The
	// details take four requests, and only one is left for them
	let (listed, detail) = gated(Arc::clone(&gate) as Arc<dyn Gate>, async {
		let listed = client.list(deadline).await;
		let detail = client.detail(&id, deadline).await;

		(listed, detail)
	})
	.await;
	let inside = mock.requests().len();
	let outside = client.detail(&id, deadline).await;

	assert!(listed.is_ok());
	assert!(matches!(detail, Err(Error::Throttled { .. })), "{detail:?}");
	// The two it let through went out, and nothing else of what it was asked about
	assert_eq!(inside, 2);
	assert!(gate.asked.load(Ordering::SeqCst) >= 3);
	// Outside the gate, nothing is limited
	assert!(outside.is_ok());
	Ok(())
}
