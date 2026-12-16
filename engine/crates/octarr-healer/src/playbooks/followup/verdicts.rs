//! What the healer says of each transfer, shared through the head with any service that lists
//! transfers. Read from the healer's own table and nothing else; while the healer is off there
//! is no verdict.

use octarr_core::log;
use octarr_core::service::verdicts::{
	StrikeCount, TransferVerdict, VerdictKind, VerdictLink, VerdictSource,
};
use octarr_core::service::{BoxFuture, Context};

use super::store;

/// What the healer answers the shared verdicts with.
#[derive(Debug, Clone)]
pub struct HealerVerdicts {
	context: Context,
}

impl HealerVerdicts {
	#[must_use]
	pub fn new(context: Context) -> Self {
		Self { context }
	}
}

impl VerdictSource for HealerVerdicts {
	fn transfers<'a>(&'a self, ids: &'a [String]) -> BoxFuture<'a, Vec<TransferVerdict>> {
		Box::pin(async move {
			if !self.context.is_on() || ids.is_empty() {
				return Vec::new();
			}

			let rows = match store::verdicts_of(self.context.db(), ids.to_vec()).await {
				Ok(rows) => rows,
				Err(error) => {
					log::warn(format_args!(
						"healer: the transfer verdicts were not read: {error}"
					));
					return Vec::new();
				}
			};

			rows.into_iter()
				.filter_map(|(row, decision)| {
					// A healthy transfer is the Downloads page's own business: no badge for it
					let kind = VerdictKind::parse(&row.verdict)?;
					let mut verdict = TransferVerdict::new(&row.hash, kind, row.summary);
					verdict.items = row
						.items
						.iter()
						.filter_map(super::web::Link::shared)
						.collect();
					verdict.strikes = row
						.strikes
						.map(|(count, deadline_at)| StrikeCount { count, deadline_at });
					verdict.incident = row.incident.as_deref().and_then(|key| {
						VerdictLink::new("Incident", format!("/healer/#incident-{key}"))
					});
					verdict.decision = decision.as_ref().and_then(super::web::Link::shared);
					Some(verdict)
				})
				.collect()
		})
	}
}
