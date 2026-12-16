//! Desired state: what app settings must be, how far the apps have drifted from it, and what
//! changed in them that octarr did not do.
//!
//! Like the other public modules of the crate this one is pure. Adapters read the apps and the
//! action ledger; this module only compares and plans.
//!
//! - [`DesiredState::parse`] reads and validates the TOML document, and
//!   [`DesiredState::hash`] gives its [`ConfigHash`] for the Settings page.
//! - [`evaluate`] compares a [`LiveState`] with it and gives a [`DriftReport`]: a [`Finding`] per
//!   difference, each enforced, recommended or escalated as its `enforce` mode says.
//! - [`VpnInterface`] is the only interface a plan can bind the download client to, and it can
//!   only be `tun0`.
//! - [`compare`] sets two [`Snapshot`]s side by side and gives the [`OutsideChange`]s nobody
//!   recorded, with credentials masked throughout ([`Sanitized`]).
//!
//! ```
//! use std::collections::BTreeMap;
//!
//! use octarr_healer::desired::{
//!     ClientLive, DesiredState, LiveState, Remedy, Value, VpnInterface, Write, evaluate, keys,
//! };
//!
//! let desired = DesiredState::parse(
//!     r#"
//!     [qbittorrent.preferences]
//!     current_network_interface = { want = "tun0", enforce = true }
//!     max_active_downloads = { want = 3, enforce = false }
//!     "#,
//! )?;
//!
//! // The client is bound to the host's interface and runs seven downloads at once
//! let live = LiveState {
//!     client: Some(ClientLive {
//!         interface: Some("eth0".to_owned()),
//!         settings: BTreeMap::from([(keys::MAX_ACTIVE_DOWNLOADS.to_owned(), Value::Int(7))]),
//!     }),
//!     ..LiveState::default()
//! };
//!
//! let report = evaluate(&desired, &live);
//! let actions: Vec<_> = report.actions().map(|action| &action.write).collect();
//! assert_eq!(actions, [&Write::BindInterface(VpnInterface::TUN0)]);
//!
//! // The limit is report-only: the finding holds the fix, and nothing carries it out
//! let limit = &report.findings[1];
//! assert!(matches!(limit.remedy, Remedy::Recommend(_)));
//! assert_eq!(limit.diff(), "download client › max_active_downloads: 7 → 3");
//!
//! // A document that names anything but the tunnel is refused
//! assert!(DesiredState::parse(
//!     r#"qbittorrent.preferences.current_network_interface = { want = "eth0", enforce = true }"#
//! )
//! .is_err());
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod changes;
mod document;
mod drift;
mod hash;
mod json;
mod redact;
mod value;
mod vpn;

#[cfg(test)]
mod tests;

pub use changes::{
	ChangeKind, Completeness, FieldChange, FieldOp, FieldWrite, ObjectKey, ObjectKind,
	OutsideChange, OwnChange, OwnWrite, Restore, Revision, Snapshot, Unavailable, WriteOutcome,
	compare,
};
pub use document::{
	ArrKind, ArrPolicy, COVERAGE_VALUES, ClientPolicy, Coverage, DesiredError, DesiredState,
	EMBEDDED_SUBTITLE_VALUES, FAIL_DOWNLOAD_VALUES, InterfaceRule, LIBRARY_ENFORCEABLE, Membership,
	PROPERS_AND_REPACKS_VALUES, ParseError, ParseErrorKind, Problem, ProfileAssertion,
	ProwlarrPolicy, SUBTITLE_MODE_VALUES, Selector, USER_ENFORCEABLE, Violation, keys,
};
pub use drift::{
	Action, ArrLive, ClientLive, Context, DriftReport, Escalation, FailureReason, Fields, Finding,
	IndexerLive, JellyfinLive, LiveState, LowScore, Member, MemberKind, ProfileFailure,
	ProfileLive, Remedy, Subject, Write, evaluate, evaluate_with, target,
};
pub use hash::ConfigHash;
pub use redact::{Node, Sanitized, is_secret_key, sanitize_text};
pub use value::{Enforce, Rule, Setting, Value};
pub use vpn::{NotAVpnInterface, VpnInterface};
