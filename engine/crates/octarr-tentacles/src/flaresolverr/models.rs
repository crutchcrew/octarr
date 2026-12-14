//! `FlareSolverr`'s one record, as far as octarr reads it.
//!
//! Checked against `dtos.py` and `flaresolverr_service.py` in `FlareSolverr`'s source at the tag
//! `v3.5.2`. The record has no id: every field that is missing or null reads as empty.

use serde::{Deserialize, Serialize};

/// What `FlareSolverr` says once it is ready, in `msg`.
pub const READY_MESSAGE: &str = "FlareSolverr is ready!";

/// What `FlareSolverr` answers on its index. `IndexResponse` in the source.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Index {
	/// The greeting. `msg` in the API.
	#[serde(default, rename = "msg")]
	pub message: Option<String>,
	/// `FlareSolverr`'s version, such as `3.5.2`. Empty when it sends none.
	#[serde(default, deserialize_with = "crate::http::or_default")]
	pub version: String,
	/// The user agent of the browser `FlareSolverr` drives. An indexer behind a challenge has to
	/// be asked with the same one as the browser that solved it.
	#[serde(default)]
	pub user_agent: Option<String>,
}

impl Index {
	/// Whether the greeting is the one `FlareSolverr` sends when it is ready.
	///
	/// `FlareSolverr` starts its browser, and reads the user agent from it, before it listens. So
	/// an answer at all already means the browser works, and this only tells `FlareSolverr` from
	/// another app that answers JSON on `/`.
	#[must_use]
	pub fn is_ready(&self) -> bool {
		self.message.as_deref() == Some(READY_MESSAGE)
	}
}
