//! The writes the reconcilers and the playbooks ask the kernel for, as they ride in a proposal's
//! parameters, and which playbook, operation and target each belongs to.
//!
//! A [`FleetWrite`] reads back from the ledger exactly as it was proposed: unknown fields are
//! refused, so a proposal made through the API can't slip a field past the type. The client's
//! preferences have no field that takes an interface name. Binding the session is a switch,
//! [`FleetWrite::ClientPreferences::bind_tunnel`], and the only interface it binds is `tun0`.

use octarr_core::actions::{Class, Target};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};

use crate::desired::{ArrKind, MemberKind, ObjectKey, ObjectKind, Subject, Value, Write, keys};

use super::changes::holds_mask;

/// Which media manager a write goes to, as the proposal names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Arr {
	Sonarr,
	Radarr,
}

impl Arr {
	pub(crate) const fn of(kind: ArrKind) -> Self {
		match kind {
			ArrKind::Sonarr => Self::Sonarr,
			ArrKind::Radarr => Self::Radarr,
		}
	}

	pub(crate) const fn kind(self) -> ArrKind {
		match self {
			Self::Sonarr => ArrKind::Sonarr,
			Self::Radarr => ArrKind::Radarr,
		}
	}

	pub(crate) const fn as_str(self) -> &'static str {
		self.kind().as_str()
	}
}

/// What is moved onto another profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Item {
	Series,
	Movie,
}

/// One write, as the kernel's ledger keeps it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum FleetWrite {
	/// The download client's own preferences. There is no interface field: `bind_tunnel` binds
	/// the session to `tun0` and nothing else.
	ClientPreferences {
		client: String,
		#[serde(default)]
		bind_tunnel: bool,
		#[serde(default)]
		listen_port: Option<u16>,
		#[serde(default)]
		max_active_downloads: Option<u32>,
		#[serde(default)]
		dont_count_slow_torrents: Option<bool>,
		#[serde(default)]
		excluded_file_names: Option<String>,
	},
	/// The client's global limits, in bytes per second; `None` lifts one.
	SpeedLimits {
		client: String,
		download: Option<u64>,
		upload: Option<u64>,
	},
	/// The client's alternative speed limits, on or off.
	AltSpeeds { client: String, on: bool },
	/// One setting of a media manager, by its normalized key.
	ArrSetting { arr: Arr, key: String, value: Json },
	/// One setting of one of a media manager's indexers, by its normalized key.
	IndexerSetting {
		arr: Arr,
		id: i64,
		key: String,
		value: Json,
	},
	/// Fields of an indexer put back as they were before an outside change.
	IndexerFields {
		arr: Arr,
		id: i64,
		fields: Map<String, Json>,
	},
	/// A deleted indexer created again from its last masked snapshot.
	RecreateIndexer { arr: Arr, payload: Json },
	/// Fields of a media manager's media-management settings put back.
	ConfigFields {
		arr: Arr,
		section: String,
		fields: Map<String, Json>,
	},
	/// A series or a movie moved onto a managed profile.
	MoveToProfile {
		arr: Arr,
		item: Item,
		id: i64,
		profile: String,
	},
	/// octarr's webhook registered in a media manager.
	RegisterWebhook { arr: Arr },
	/// One request default of the request app, on its default server for one media manager.
	SeerrDefault {
		arr: Arr,
		server_id: i64,
		key: String,
		value: Json,
	},
	/// One option of a Jellyfin library: its name, and the id Jellyfin keeps it under.
	LibraryOption {
		library: String,
		item_id: String,
		key: String,
		value: Json,
	},
	/// One preference of a Jellyfin user: the name, and the id Jellyfin keeps them under.
	UserPreference {
		user: String,
		user_id: String,
		key: String,
		value: Json,
		/// Planned where the user had set nothing: a value they set since is theirs and stays.
		#[serde(default)]
		if_unset: bool,
	},
	/// A release grabbed for an item.
	GrabRelease {
		arr: Arr,
		guid: String,
		indexer_id: i64,
		/// What the item is, for the stopgap ledger and the file check: `series:<id>` or
		/// `movie:<id>`.
		item: String,
		/// The episodes the grab is for, when it is a series: what the import is handed.
		#[serde(default)]
		episodes: Vec<i64>,
		/// Every episode the release holds, asked for or not. The app fetches the whole
		/// release, so what it may replace is read over these.
		#[serde(default, skip_serializing_if = "Vec::is_empty")]
		covers: Vec<i64>,
		/// The release title, which the queue shows once the grab landed.
		#[serde(default)]
		title: String,
	},
}

/// What a playbook is, as the healer registers it with the kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PlaybookSpec {
	pub name: &'static str,
	pub title: &'static str,
	pub class: Class,
	pub operation: &'static str,
	/// Its actions replace files: the kernel reads what before it judges each.
	pub replaces: bool,
}

/// The operations a permit names, as the tentacles spend them.
pub(crate) mod operation {
	pub(crate) use octarr_tentacles::download::operation::{
		SET_ALT_SPEEDS, SET_PREFERENCES, SET_SPEED_LIMITS,
	};
	pub(crate) use octarr_tentacles::settings_write::operation::{
		CREATE_INDEXER, MOVE_TO_PROFILE, REGISTER_WEBHOOK, SET_CONFIG, SET_LIBRARY_OPTIONS,
		SET_SERVER_DEFAULTS, SET_USER_CONFIGURATION, UPDATE_INDEXER,
	};
	pub(crate) use octarr_tentacles::sonarr::operation::GRAB;
}

macro_rules! playbooks {
	($( $const:ident = $name:literal, $title:literal, $class:ident, $op:ident, $replaces:literal; )+) => {
		$( pub(crate) const $const: PlaybookSpec = PlaybookSpec {
			name: $name,
			title: $title,
			class: Class::$class,
			operation: operation::$op,
			replaces: $replaces,
		}; )+

		/// Every playbook the healer registers.
		pub(crate) const PLAYBOOKS: &[PlaybookSpec] = &[$( $const ),+];
	};
}

playbooks! {
	CLIENT_TUNNEL = "client-tunnel", "Bind the download client to the VPN tunnel", A1, SET_PREFERENCES, false;
	CLIENT_PORT = "client-port", "Set the client's listen port to the forwarded port", A1, SET_PREFERENCES, false;
	CLIENT_PREFERENCES = "client-preferences", "Set the client's declared preferences", A1, SET_PREFERENCES, false;
	CLIENT_SPEED_LIMITS = "client-speed-limits", "Set the client's speed limits", A1, SET_SPEED_LIMITS, false;
	CLIENT_ALT_SPEEDS = "client-alt-speeds", "Switch the client's alternative speeds", A1, SET_ALT_SPEEDS, false;
	CLIENT_ACTIVE_LIMIT = "client-active-limit", "Set how many downloads run at once", A1, SET_PREFERENCES, false;
	ARR_SETTING = "arr-setting", "Set a media manager's declared setting", A1, SET_CONFIG, false;
	ARR_INDEXER = "arr-indexer", "Set an indexer's declared setting", A1, UPDATE_INDEXER, false;
	ARR_REHOME = "arr-rehome", "Move an item onto a managed profile", A1, MOVE_TO_PROFILE, false;
	ARR_WEBHOOK = "arr-webhook", "Register octarr's webhook", A1, REGISTER_WEBHOOK, false;
	SEERR_DEFAULTS = "seerr-defaults", "Set the request defaults", A1, SET_SERVER_DEFAULTS, false;
	JELLYFIN_LIBRARY = "jellyfin-library", "Set a library's declared options", A1, SET_LIBRARY_OPTIONS, false;
	JELLYFIN_USER = "jellyfin-user", "Set a user's unset preference", A1, SET_USER_CONFIGURATION, false;
	RESTORE_INDEXER = "restore-indexer", "Recreate an indexer deleted outside octarr", A3, CREATE_INDEXER, false;
	RESTORE_INDEXER_FIELDS = "restore-indexer-fields", "Put back an indexer changed outside octarr", A3, UPDATE_INDEXER, false;
	RESTORE_CONFIG = "restore-config", "Put back settings changed outside octarr", A3, SET_CONFIG, false;
	RESTORE_CLIENT = "restore-client", "Put back client preferences changed outside octarr", A3, SET_PREFERENCES, false;
	STOPGAP_GRAB = "stopgap-grab", "Grab a stopgap while nothing the profile accepts exists", A2, GRAB, true;
	FILL_NOW = "fill-now", "Fill a gap now, without the waiting period", A2, GRAB, true;
	OVERRIDE_GRAB = "override-grab", "Grab a release the profile turns down", A3, GRAB, true;
	PACK_GRAB = "pack-grab", "Grab a pack for the missing episodes alone", A3, GRAB, true;
}

impl PlaybookSpec {
	/// Whether `write` is one this playbook makes: the variant, and for a client's preferences
	/// which of them it sets. A write that only another playbook makes is refused, whatever
	/// operation the two share.
	pub(crate) fn makes(&self, write: &FleetWrite) -> bool {
		let name = self.name;
		match write {
			FleetWrite::ClientPreferences {
				bind_tunnel,
				listen_port,
				max_active_downloads,
				dont_count_slow_torrents,
				excluded_file_names,
				..
			} => {
				let others = max_active_downloads.is_some()
					|| dont_count_slow_torrents.is_some()
					|| excluded_file_names.is_some();
				if name == CLIENT_TUNNEL.name {
					*bind_tunnel && listen_port.is_none() && !others
				} else if name == CLIENT_PORT.name {
					!*bind_tunnel && listen_port.is_some() && !others
				} else if name == CLIENT_PREFERENCES.name {
					!*bind_tunnel && listen_port.is_none() && others
				} else if name == CLIENT_ACTIVE_LIMIT.name {
					!*bind_tunnel
						&& listen_port.is_none()
						&& max_active_downloads.is_some()
						&& dont_count_slow_torrents.is_none()
						&& excluded_file_names.is_none()
				} else {
					name == RESTORE_CLIENT.name && !*bind_tunnel
				}
			}
			FleetWrite::SpeedLimits { .. } => name == CLIENT_SPEED_LIMITS.name,
			FleetWrite::AltSpeeds { .. } => name == CLIENT_ALT_SPEEDS.name,
			FleetWrite::ArrSetting { key, .. } => name == ARR_SETTING.name && !is_webhook(key),
			FleetWrite::IndexerSetting { .. } => name == ARR_INDEXER.name,
			FleetWrite::IndexerFields { fields, .. } => {
				name == RESTORE_INDEXER_FIELDS.name && !holds_mask(&Json::Object(fields.clone()))
			}
			FleetWrite::RecreateIndexer { payload, .. } => {
				name == RESTORE_INDEXER.name && !holds_mask(payload)
			}
			FleetWrite::ConfigFields { fields, .. } => {
				name == RESTORE_CONFIG.name && !holds_mask(&Json::Object(fields.clone()))
			}
			FleetWrite::MoveToProfile { .. } => name == ARR_REHOME.name,
			FleetWrite::RegisterWebhook { .. } => name == ARR_WEBHOOK.name,
			FleetWrite::SeerrDefault { .. } => name == SEERR_DEFAULTS.name,
			FleetWrite::LibraryOption { .. } => name == JELLYFIN_LIBRARY.name,
			FleetWrite::UserPreference { .. } => name == JELLYFIN_USER.name,
			FleetWrite::GrabRelease { .. } => [
				STOPGAP_GRAB.name,
				FILL_NOW.name,
				OVERRIDE_GRAB.name,
				PACK_GRAB.name,
			]
			.contains(&name),
		}
	}
}

/// The playbook named `name`.
#[cfg(test)]
pub(crate) fn spec(name: &str) -> Option<PlaybookSpec> {
	PLAYBOOKS.iter().copied().find(|spec| spec.name == name)
}

impl FleetWrite {
	/// The episodes a grab may touch: the release is fetched whole, so every episode it holds
	/// counts beside the ones it was asked for. Empty for any other write.
	pub(crate) fn touched(&self) -> Vec<i64> {
		let Self::GrabRelease {
			episodes, covers, ..
		} = self
		else {
			return Vec::new();
		};
		episodes
			.iter()
			.chain(covers)
			.copied()
			.collect::<std::collections::BTreeSet<_>>()
			.into_iter()
			.collect()
	}

	/// Reads a proposal's parameters back.
	pub(crate) fn from_params(params: &Json) -> Result<Self, String> {
		serde_json::from_value(params.clone())
			.map_err(|error| format!("the parameters are not a write the healer makes: {error}"))
	}

	/// The parameters a proposal carries.
	pub(crate) fn params(&self) -> Json {
		serde_json::to_value(self).unwrap_or(Json::Null)
	}

	/// The operation its permit must allow.
	pub(crate) fn operation(&self) -> &'static str {
		match self {
			Self::ClientPreferences { .. } => operation::SET_PREFERENCES,
			Self::SpeedLimits { .. } => operation::SET_SPEED_LIMITS,
			Self::AltSpeeds { .. } => operation::SET_ALT_SPEEDS,
			Self::ArrSetting { key, .. } if is_webhook(key) => operation::REGISTER_WEBHOOK,
			Self::ArrSetting { .. } | Self::ConfigFields { .. } => operation::SET_CONFIG,
			Self::IndexerSetting { .. } | Self::IndexerFields { .. } => operation::UPDATE_INDEXER,
			Self::RecreateIndexer { .. } => operation::CREATE_INDEXER,
			Self::MoveToProfile { .. } => operation::MOVE_TO_PROFILE,
			Self::RegisterWebhook { .. } => operation::REGISTER_WEBHOOK,
			Self::SeerrDefault { .. } => operation::SET_SERVER_DEFAULTS,
			Self::LibraryOption { .. } => operation::SET_LIBRARY_OPTIONS,
			Self::UserPreference { .. } => operation::SET_USER_CONFIGURATION,
			Self::GrabRelease { .. } => operation::GRAB,
		}
	}

	/// Whether it binds a session to an interface: only [`FleetWrite::ClientPreferences`] with
	/// `bind_tunnel`, and that binds `tun0`.
	#[cfg(test)]
	pub(crate) const fn binds(&self) -> Option<crate::desired::VpnInterface> {
		match self {
			Self::ClientPreferences {
				bind_tunnel: true, ..
			} => Some(crate::desired::VpnInterface::TUN0),
			_ => None,
		}
	}

	/// The thing the kernel judges the action by: what the tentacle's permit is spent on.
	pub(crate) fn target(&self) -> Target {
		use octarr_tentacles::download::CLIENT;
		use octarr_tentacles::settings_write::target as kind;

		match self {
			Self::ClientPreferences { client, .. }
			| Self::SpeedLimits { client, .. }
			| Self::AltSpeeds { client, .. } => Target::new(CLIENT, client.clone()),
			Self::ArrSetting { key, .. } if is_webhook(key) => Target::new(kind::WEBHOOK, "octarr"),
			Self::ArrSetting { key, .. } => Target::new(kind::CONFIG, section_of(key)),
			Self::ConfigFields { section, .. } => Target::new(kind::CONFIG, section.clone()),
			Self::IndexerSetting { id, .. } | Self::IndexerFields { id, .. } => {
				Target::new(kind::INDEXER, id.to_string())
			}
			Self::RecreateIndexer { payload, .. } => Target::new(
				kind::INDEXER,
				payload
					.get("name")
					.and_then(Json::as_str)
					.unwrap_or_default()
					.to_owned(),
			),
			Self::MoveToProfile { item, id, .. } => Target::new(
				match item {
					Item::Series => kind::SERIES,
					Item::Movie => kind::MOVIE,
				},
				id.to_string(),
			),
			Self::RegisterWebhook { .. } => Target::new(kind::WEBHOOK, "octarr"),
			Self::SeerrDefault { arr, server_id, .. } => {
				Target::new(kind::SERVER, format!("{}:{server_id}", arr.as_str()))
			}
			Self::LibraryOption { item_id, .. } => Target::new(kind::LIBRARY, item_id.clone()),
			Self::UserPreference { user_id, .. } => Target::new(kind::USER, user_id.clone()),
			Self::GrabRelease {
				guid, indexer_id, ..
			} => octarr_tentacles::sonarr::release_target(*indexer_id, guid),
		}
	}

	/// The app instance the write goes to, as the configuration names it, given the names of
	/// the instances of each kind.
	pub(crate) fn app(&self, names: &AppNames) -> Option<String> {
		match self {
			Self::ClientPreferences { client, .. }
			| Self::SpeedLimits { client, .. }
			| Self::AltSpeeds { client, .. } => Some(client.clone()),
			Self::ArrSetting { arr, .. }
			| Self::IndexerSetting { arr, .. }
			| Self::IndexerFields { arr, .. }
			| Self::RecreateIndexer { arr, .. }
			| Self::ConfigFields { arr, .. }
			| Self::MoveToProfile { arr, .. }
			| Self::RegisterWebhook { arr }
			| Self::GrabRelease { arr, .. } => names.arr(*arr),
			Self::SeerrDefault { .. } => names.seerr.clone(),
			Self::LibraryOption { .. } | Self::UserPreference { .. } => names.jellyfin.clone(),
		}
	}

	/// The watched object it changes, for the outside-changes log to set aside.
	pub(crate) fn object(&self, names: &AppNames) -> Option<ObjectKey> {
		let app = self.app(names)?;
		match self {
			Self::ClientPreferences { .. } | Self::SpeedLimits { .. } => Some(ObjectKey::new(
				app,
				ObjectKind::ClientPreferences,
				PREFERENCES_ID,
			)),
			Self::ArrSetting { key, .. } if section_of(key) == MEDIA_MANAGEMENT => Some(
				ObjectKey::new(app, ObjectKind::MediaManagement, MEDIA_MANAGEMENT),
			),
			Self::ConfigFields { section, .. } if section == MEDIA_MANAGEMENT => Some(
				ObjectKey::new(app, ObjectKind::MediaManagement, MEDIA_MANAGEMENT),
			),
			Self::IndexerSetting { id, .. } | Self::IndexerFields { id, .. } => {
				Some(ObjectKey::new(app, ObjectKind::Indexer, id.to_string()))
			}
			_ => None,
		}
	}
}

/// The fixed id the client's preferences are watched under.
pub(crate) const PREFERENCES_ID: &str = "preferences";

/// The section of the arrs' config that holds media management, and its watched id.
pub(crate) const MEDIA_MANAGEMENT: &str = "mediamanagement";

/// The section of the arrs' config that holds download handling.
pub(crate) const DOWNLOAD_CLIENT: &str = "downloadclient";

fn is_webhook(key: &str) -> bool {
	key == keys::WEBHOOK
}

/// The config section a media manager's setting lives in.
pub(crate) fn section_of(key: &str) -> &'static str {
	match key {
		keys::COMPLETED_DOWNLOAD_HANDLING => DOWNLOAD_CLIENT,
		_ => MEDIA_MANAGEMENT,
	}
}

/// The app instances of each kind, as the configuration names them: the first of each.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AppNames {
	pub sonarr: Option<String>,
	pub radarr: Option<String>,
	pub seerr: Option<String>,
	pub jellyfin: Option<String>,
	pub clients: Vec<String>,
	pub gluetun: Option<String>,
}

impl AppNames {
	pub(crate) fn arr(&self, arr: Arr) -> Option<String> {
		match arr {
			Arr::Sonarr => self.sonarr.clone(),
			Arr::Radarr => self.radarr.clone(),
		}
	}
}

/// A desired-state value as JSON.
pub(crate) fn json_of(value: &Value) -> Json {
	match value {
		Value::Bool(flag) => Json::Bool(*flag),
		Value::Int(number) => Json::from(*number),
		Value::Text(text) => Json::String(text.clone()),
		Value::List(items) => Json::Array(items.iter().cloned().map(Json::String).collect()),
	}
}

/// JSON as a desired-state value, where it has that shape.
pub(crate) fn value_of(json: &Json) -> Option<Value> {
	match json {
		Json::Bool(flag) => Some(Value::Bool(*flag)),
		Json::Number(number) => number.as_i64().map(Value::Int),
		Json::String(text) => Some(Value::Text(text.clone())),
		Json::Array(items) => items
			.iter()
			.map(|item| item.as_str().map(str::to_owned))
			.collect::<Option<Vec<_>>>()
			.map(Value::List),
		Json::Null | Json::Object(_) => None,
	}
}

/// The ids the apps keep things under that a drift report names by name: what a write needs to
/// name its target as the tentacle spends its permit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LiveIds {
	/// The download clients that were read.
	pub clients: Vec<String>,
	/// The request app's default server for each media manager.
	pub seerr_servers: std::collections::BTreeMap<ArrKind, i64>,
	/// Jellyfin's libraries, by name.
	pub libraries: std::collections::BTreeMap<String, String>,
	/// Jellyfin's users, by name.
	pub users: std::collections::BTreeMap<String, String>,
}

/// The proposals a drift report's write becomes, each with the playbook that carries it. None
/// for a write octarr only ever recommends, or one whose target was not read.
#[expect(
	clippy::too_many_lines,
	reason = "One arm per kind of drift write, each mapped to the app's own"
)]
pub(crate) fn from_drift(write: &Write, ids: &LiveIds) -> Vec<(PlaybookSpec, FleetWrite)> {
	let clients = &ids.clients;
	let each_client = |make: &dyn Fn(String) -> FleetWrite, spec: PlaybookSpec| {
		clients
			.iter()
			.map(|client| (spec, make(client.clone())))
			.collect::<Vec<_>>()
	};
	match write {
		Write::BindInterface(_) => each_client(
			&|client| FleetWrite::ClientPreferences {
				client,
				bind_tunnel: true,
				listen_port: None,
				max_active_downloads: None,
				dont_count_slow_torrents: None,
				excluded_file_names: None,
			},
			CLIENT_TUNNEL,
		),
		Write::Set {
			subject: Subject::Client,
			key,
			value,
		} => {
			let (max, slow, excluded) = match (key.as_str(), value) {
				(keys::MAX_ACTIVE_DOWNLOADS, Value::Int(limit)) => {
					(u32::try_from(*limit).ok(), None, None)
				}
				(keys::DONT_COUNT_SLOW_TORRENTS, Value::Bool(dont)) => (None, Some(*dont), None),
				(keys::EXCLUDED_FILE_NAMES, Value::List(patterns)) => {
					(None, None, Some(patterns.join("\n")))
				}
				(keys::EXCLUDED_FILE_NAMES, Value::Text(patterns)) => {
					(None, None, Some(patterns.clone()))
				}
				_ => return Vec::new(),
			};
			if max.is_none() && slow.is_none() && excluded.is_none() {
				return Vec::new();
			}
			each_client(
				&|client| FleetWrite::ClientPreferences {
					client,
					bind_tunnel: false,
					listen_port: None,
					max_active_downloads: max,
					dont_count_slow_torrents: slow,
					excluded_file_names: excluded.clone(),
				},
				CLIENT_PREFERENCES,
			)
		}
		Write::Set {
			subject: Subject::Arr(arr),
			key,
			value,
		} if key == keys::WEBHOOK => {
			if matches!(value, Value::Bool(true)) {
				vec![(
					ARR_WEBHOOK,
					FleetWrite::RegisterWebhook { arr: Arr::of(*arr) },
				)]
			} else {
				Vec::new()
			}
		}
		Write::Set {
			subject: Subject::Arr(arr),
			key,
			value,
		} => vec![(
			ARR_SETTING,
			FleetWrite::ArrSetting {
				arr: Arr::of(*arr),
				key: key.clone(),
				value: json_of(value),
			},
		)],
		Write::Set {
			subject: Subject::Indexer { arr, id, .. },
			key,
			value,
		} => i64::try_from(*id).ok().map_or_else(Vec::new, |id| {
			vec![(
				ARR_INDEXER,
				FleetWrite::IndexerSetting {
					arr: Arr::of(*arr),
					id,
					key: key.clone(),
					value: json_of(value),
				},
			)]
		}),
		Write::Set {
			subject: Subject::Seerr(arr),
			key,
			value,
		} => ids
			.seerr_servers
			.get(arr)
			.map_or_else(Vec::new, |server_id| {
				vec![(
					SEERR_DEFAULTS,
					FleetWrite::SeerrDefault {
						arr: Arr::of(*arr),
						server_id: *server_id,
						key: key.clone(),
						value: json_of(value),
					},
				)]
			}),
		Write::Set {
			subject: Subject::Library(library),
			key,
			value,
		} => ids.libraries.get(library).map_or_else(Vec::new, |item_id| {
			vec![(
				JELLYFIN_LIBRARY,
				FleetWrite::LibraryOption {
					library: library.clone(),
					item_id: item_id.clone(),
					key: key.clone(),
					value: json_of(value),
				},
			)]
		}),
		Write::Set {
			subject: Subject::User(user),
			key,
			value,
		} => ids.users.get(user).map_or_else(Vec::new, |user_id| {
			vec![(
				JELLYFIN_USER,
				FleetWrite::UserPreference {
					user: user.clone(),
					user_id: user_id.clone(),
					key: key.clone(),
					value: json_of(value),
					if_unset: false,
				},
			)]
		}),
		Write::MoveToProfile {
			arr,
			kind,
			id,
			profile,
		} => {
			let item = match kind {
				MemberKind::Series => Item::Series,
				MemberKind::Movie => Item::Movie,
				// Collections and import lists are moved by hand: no tentacle writes them
				MemberKind::Collection | MemberKind::ImportList => return Vec::new(),
			};
			i64::try_from(*id).ok().map_or_else(Vec::new, |id| {
				vec![(
					ARR_REHOME,
					FleetWrite::MoveToProfile {
						arr: Arr::of(*arr),
						item,
						id,
						profile: profile.clone(),
					},
				)]
			})
		}
		Write::RegisterWebhook(arr) => {
			vec![(
				ARR_WEBHOOK,
				FleetWrite::RegisterWebhook { arr: Arr::of(*arr) },
			)]
		}
		// Deleting a profile and anything on a subject not written above is the owner's to do
		Write::DeleteProfile { .. } | Write::Set { .. } => Vec::new(),
	}
}
