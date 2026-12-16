//! The metadata provider's tier, switched off by default: a provider asked about files the mapper
//! could not place.
//!
//! Off unless the owner turns it on, and while it is off no provider is asked and nothing leaves
//! the process. A provider's answer never imports anything by itself: it fills in a review's
//! proposal, which the owner approves or changes.

use std::sync::Arc;

use octarr_core::service::BoxFuture;

use super::arr::Arrs;
use super::review::{ReviewDraft, ReviewTarget};
use crate::settings::ImportPolicy;

/// A metadata provider that knows other episode orders, such as production codes.
pub trait Enricher: Send + Sync {
	/// The episodes of `series` in the arr `app` that the file named `name` is, by the arr's ids,
	/// when the provider knows.
	fn lookup<'a>(
		&'a self,
		app: &'a str,
		series: i64,
		name: &'a str,
	) -> BoxFuture<'a, Option<Vec<i64>>>;
}

/// No provider: asks nothing and knows nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct Disabled;

impl Enricher for Disabled {
	fn lookup<'a>(
		&'a self,
		_app: &'a str,
		_series: i64,
		_name: &'a str,
	) -> BoxFuture<'a, Option<Vec<i64>>> {
		Box::pin(async { None })
	}
}

/// The arrs' own parsers as the provider: each knows the metadata of the series it holds, such as
/// other episode orders, and is asked only about a file of a series it knows.
pub struct ArrParser(pub Arc<dyn Arrs>);

impl Enricher for ArrParser {
	fn lookup<'a>(
		&'a self,
		app: &'a str,
		series: i64,
		name: &'a str,
	) -> BoxFuture<'a, Option<Vec<i64>>> {
		Box::pin(async move {
			let arr = self.0.arr(app)?;
			let file = name.rsplit(['/', '\\']).next().unwrap_or(name);
			let (parsed, episodes) = arr.parsed(file).await.ok()??;

			(parsed == series && !episodes.is_empty()).then_some(episodes)
		})
	}
}

/// The provider the live import pass asks: the arrs' parsers when the policy's switch is on,
/// else [`Disabled`].
#[must_use]
pub fn live(policy: &ImportPolicy, arrs: Arc<dyn Arrs>) -> Arc<dyn Enricher> {
	allowed(policy, Some(Arc::new(ArrParser(arrs))))
}

/// The provider the policy allows: `provider` when the switch is on, else [`Disabled`].
#[must_use]
pub fn allowed(policy: &ImportPolicy, provider: Option<Arc<dyn Enricher>>) -> Arc<dyn Enricher> {
	match provider {
		Some(provider) if policy.metadata => provider,
		_ => Arc::new(Disabled),
	}
}

/// Fills in a proposal for each file of `draft` that has none, from `enricher`, where the target
/// it names is one the review offers. Such a file stays unsure: the owner decides.
pub async fn enrich(draft: &mut ReviewDraft, enricher: &dyn Enricher) {
	for file in &mut draft.files {
		if file.proposed.is_some() || !file.flags.is_empty() {
			continue;
		}
		let Some(episodes) = enricher.lookup(&draft.app, draft.series, &file.path).await else {
			continue;
		};
		let value = ReviewTarget::value_of(&episodes);

		if draft.targets.iter().any(|target| target.value == value) {
			file.proposed = Some(value);
			file.tier = 5;
			file.confident = false;
			file.note = Some("Proposed from the metadata provider: check it.".to_owned());
		}
	}
}
