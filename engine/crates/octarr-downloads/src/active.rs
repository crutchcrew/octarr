//! Live transfer numbers for the content library.

use crate::model::{ClientHealth, DownloadState, TransferRow};
use crate::poll::Look;
use serde::Serialize;

/// The live `ActiveTransfer` response.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "downloads-active.ts"))]
pub struct ActiveTransfer {
	/// Opaque reference shared with the healer.
	pub reference: String,
	pub client: String,
	pub state: DownloadState,
	/// Fraction complete, from zero through one.
	pub progress: f64,
	/// Bytes selected for download.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub size: u64,
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub downloaded: u64,
	/// Bytes per second.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub download_speed: u64,
	/// Bytes per second.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub upload_speed: u64,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub eta_seconds: Option<u64>,
	pub seeds: Option<u32>,
	pub peers: Option<u32>,
}

/// The live `SilentClient` response.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "downloads-active.ts"))]
pub struct SilentClient {
	pub name: String,
	/// Why the client did not answer.
	pub problem: Option<String>,
}

/// The live `ActiveAnswer` response.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "downloads-active.ts"))]
pub struct ActiveAnswer {
	/// Every transfer except seeding and completed transfers.
	pub transfers: Vec<ActiveTransfer>,
	/// Total bytes per second reported by the clients.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub download_speed: u64,
	/// Total bytes per second reported by the clients.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub upload_speed: u64,
	/// Clients whose health is neither OK nor unknown.
	pub silent: Vec<SilentClient>,
	/// Newest transfer list time in Unix milliseconds.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub polled_at: Option<i64>,
}

fn transfers(rows: Vec<TransferRow>) -> Vec<ActiveTransfer> {
	rows.into_iter()
		.filter(|r| !matches!(r.state, DownloadState::Seeding | DownloadState::Completed))
		.map(|r| ActiveTransfer {
			reference: octarr_tentacles::download::transfer_reference(&r.client, &r.id),
			client: r.client,
			state: r.state,
			progress: r.progress,
			size: r.size,
			downloaded: r.downloaded,
			download_speed: r.download_speed,
			upload_speed: r.upload_speed,
			eta_seconds: r.eta_seconds,
			seeds: r.seeds,
			peers: r.peers,
		})
		.collect()
}

pub(crate) fn answer(look: &Look) -> ActiveAnswer {
	let panels = look.panels();
	ActiveAnswer {
		transfers: transfers(look.rows()),
		download_speed: panels
			.iter()
			.filter_map(|p| p.download_speed)
			.fold(0, u64::saturating_add),
		upload_speed: panels
			.iter()
			.filter_map(|p| p.upload_speed)
			.fold(0, u64::saturating_add),
		silent: panels
			.into_iter()
			.filter(|p| !matches!(p.health, ClientHealth::Ok | ClientHealth::Unknown))
			.map(|p| SilentClient {
				name: p.name,
				problem: p.problem,
			})
			.collect(),
		polled_at: look.at(),
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	#[test]
	fn active_transfers_exclude_finished_work_and_identifying_fields()
	-> Result<(), serde_json::Error> {
		let rows = [
			DownloadState::Downloading,
			DownloadState::Seeding,
			DownloadState::Completed,
			DownloadState::Paused,
			DownloadState::Error,
		]
		.into_iter()
		.map(|state| TransferRow {
			client: "client".into(),
			client_kind: octarr_core::apps::Kind::QBittorrent,
			id: "a-private-id".into(),
			name: "private name".into(),
			state,
			raw_state: "private state".into(),
			progress: 0.5,
			size: 100,
			downloaded: 50,
			uploaded: 5,
			download_speed: 7,
			upload_speed: 2,
			eta_seconds: Some(3),
			seeds: Some(4),
			peers: Some(5),
			ratio: None,
			category: None,
			save_path: Some("private path".into()),
			added_at: None,
			completed_at: None,
			private: None,
			queue_position: None,
			forced: None,
		})
		.collect();
		let result = transfers(rows);
		assert_eq!(
			result.iter().map(|t| t.state).collect::<Vec<_>>(),
			[
				DownloadState::Downloading,
				DownloadState::Paused,
				DownloadState::Error
			]
		);
		assert_eq!(
			result[0].reference,
			octarr_tentacles::download::transfer_reference("client", "a-private-id")
		);
		let value = serde_json::to_value(result)?;
		let text = serde_json::to_string(&value)?;
		for hidden in [
			"a-private-id",
			"private name",
			"private state",
			"private path",
			"\"id\"",
			"\"name\"",
			"\"savePath\"",
		] {
			assert!(!text.contains(hidden), "{hidden}");
		}
		assert_eq!(value[0]["downloadSpeed"], 7);
		assert_eq!(value[0]["etaSeconds"], 3);
		Ok(())
	}
}
