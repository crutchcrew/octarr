//! The kernel's series. Their labels are the registered services, playbooks and classes, and a
//! fixed set of results: a small set.

use super::model::Class;
use super::views::OutcomeKind;
use crate::metrics::{Counter, Gauge, RegisterError, Registry};

#[derive(Debug, Clone)]
pub(super) struct KernelMetrics {
	actions: Counter<4>,
	permits: Counter<2>,
	safe_mode: Gauge<0>,
	waiting: Gauge<0>,
}

fn result(kind: OutcomeKind) -> &'static str {
	match kind {
		OutcomeKind::Shadow => "shadow",
		OutcomeKind::Blocked => "blocked",
		OutcomeKind::NeedsDecision => "needs_decision",
		OutcomeKind::AlreadyDone => "already_done",
		OutcomeKind::Succeeded => "succeeded",
		OutcomeKind::Failed => "failed",
		OutcomeKind::Unverified => "unverified",
		OutcomeKind::Escalated => "escalated",
		OutcomeKind::Refused => "refused",
	}
}

impl KernelMetrics {
	pub(super) fn register(registry: &Registry) -> Result<Self, RegisterError> {
		let metrics = Self {
			actions: registry.counter(
				"octarr_actions_total",
				"Proposed actions, by what became of them",
				["service", "class", "playbook", "result"],
			)?,
			permits: registry.counter(
				"octarr_action_permits_total",
				"Write permits the action kernel minted, one per call to an app",
				["service", "class"],
			)?,
			safe_mode: registry.gauge(
				"octarr_safe_mode",
				"Whether safe mode is engaged (1): every write waits for an owner",
				[],
			)?,
			waiting: registry.gauge(
				"octarr_decisions_waiting",
				"Decisions waiting for the owner's answer",
				[],
			)?,
		};

		metrics.safe_mode.set([], 0.0);
		metrics.waiting.set([], 0.0);

		Ok(metrics)
	}

	pub(super) fn action(&self, service: &str, class: Class, playbook: &str, kind: OutcomeKind) {
		self.actions
			.inc([service, class.as_str(), playbook, result(kind)]);
	}

	pub(super) fn permit(&self, service: &str, class: Class) {
		self.permits.inc([service, class.as_str()]);
	}

	pub(super) fn safe_mode(&self, engaged: bool) {
		self.safe_mode.set([], f64::from(u8::from(engaged)));
	}

	pub(super) fn waiting(&self, count: i64) {
		// A count of rows: far below where a double loses a unit
		#[expect(clippy::cast_precision_loss, reason = "a count of decisions")]
		self.waiting.set([], count as f64);
	}
}
