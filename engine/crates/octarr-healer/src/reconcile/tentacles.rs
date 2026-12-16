//! The engine's [`Fleet`]: the apps the configuration names, through their tentacles.
//!
//! Reads build the desired-state module's normalized shapes from each app's own records. Writes
//! read the record they change first, change only what the write names, and send it back with the
//! one permit the kernel lent for it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, PoisonError};

use octarr_core::actions::{Replaced, Replacement, WritePermit};
use octarr_core::apps::{Apps, Named};
use octarr_core::service::BoxFuture;
use octarr_tentacles::Instant;
use octarr_tentacles::contract::ContractStatus;
use octarr_tentacles::download::DownloadClient as _;
use octarr_tentacles::gluetun::{Gluetun, VpnStatus};
use octarr_tentacles::health::Tentacle as _;
use octarr_tentacles::http::{Error, ErrorClass};
use octarr_tentacles::jellyfin::Jellyfin;
use octarr_tentacles::prowlarr::Prowlarr;
use octarr_tentacles::qbittorrent::{PreferenceChange, QBittorrent, TUNNEL_INTERFACE};
use octarr_tentacles::radarr::Radarr;
use octarr_tentacles::seerr::{Seerr, ServerKind};
use octarr_tentacles::settings_write::ConfigSection;
use octarr_tentacles::sonarr::Sonarr;
use serde_json::{Map, Value as Json};

use crate::cause::Cause;
use crate::desired::{
	ArrKind, ArrLive, ClientLive, Completeness, FAIL_DOWNLOAD_VALUES, Fields, IndexerLive,
	JellyfinLive, LIBRARY_ENFORCEABLE, Member, MemberKind, ObjectKey, ObjectKind, ProfileLive,
	USER_ENFORCEABLE, Value, keys, sanitize_text,
};
use crate::release::ArrMediaInfo;

use super::changes::config_field;
use super::fleet::{
	ClientVpn, ContractRead, Fleet, FleetError, HealthRead, Imported, LiveRead, ReleaseItem,
	ReleaseRead, ShowRead, Tunnel, VpnRead, Watched,
};
use super::paths;
use super::write::{
	AppNames, Arr, DOWNLOAD_CLIENT, FleetWrite, Item, MEDIA_MANAGEMENT, PREFERENCES_ID, section_of,
	value_of,
};

/// The name octarr's webhook is registered under in a media manager.
const WEBHOOK_NAME: &str = "octarr";

/// The apps of one moment, as the reconcilers reach them.
pub(crate) struct TentacleFleet {
	apps: Apps,
	/// Where octarr's webhook is reached, when it is configured.
	webhook_url: Option<String>,
	/// Indexers created through the kernel, for the change watcher to set aside. It
	/// outlives one fleet: the run that reads it may hold a newer one.
	created: Created,
}

/// The indexers a restore created that the change watcher has not yet set aside.
pub(crate) type Created = std::sync::Arc<Mutex<Vec<ObjectKey>>>;

impl TentacleFleet {
	pub(crate) fn new(apps: Apps, webhook_url: Option<String>, created: Created) -> Self {
		Self {
			apps,
			webhook_url,
			created,
		}
	}

	fn sonarr(&self) -> Option<Named<Sonarr>> {
		self.apps.all::<Sonarr>().into_iter().next()
	}

	fn radarr(&self) -> Option<Named<Radarr>> {
		self.apps.all::<Radarr>().into_iter().next()
	}

	fn arr(&self, arr: Arr) -> Result<ArrClient, FleetError> {
		match arr {
			Arr::Sonarr => self.sonarr().map(ArrClient::Sonarr),
			Arr::Radarr => self.radarr().map(ArrClient::Radarr),
		}
		.ok_or_else(|| FleetError::not_sent(format!("no {} is configured", arr.as_str())))
	}

	fn client(&self, name: &str) -> Result<std::sync::Arc<QBittorrent>, FleetError> {
		self.apps
			.get::<QBittorrent>(name)
			.ok_or_else(|| FleetError::not_sent(format!("no qBittorrent called {name}")))
	}

	fn seerr(&self) -> Result<std::sync::Arc<Seerr>, FleetError> {
		self.apps
			.all::<Seerr>()
			.into_iter()
			.next()
			.map(|named| named.client)
			.ok_or_else(|| FleetError::not_sent("no request app is configured"))
	}

	fn jellyfin(&self) -> Result<std::sync::Arc<Jellyfin>, FleetError> {
		self.apps
			.all::<Jellyfin>()
			.into_iter()
			.next()
			.map(|named| named.client)
			.ok_or_else(|| FleetError::not_sent("no Jellyfin is configured"))
	}
}

/// A Sonarr or a Radarr, for what both do alike.
enum ArrClient {
	Sonarr(Named<Sonarr>),
	Radarr(Named<Radarr>),
}

impl ArrClient {
	fn name(&self) -> &str {
		match self {
			Self::Sonarr(named) => &named.name,
			Self::Radarr(named) => &named.name,
		}
	}

	async fn config(&self, section: ConfigSection, deadline: Instant) -> Result<Json, Error> {
		match self {
			Self::Sonarr(named) => named.client.config_raw(section, deadline).await,
			Self::Radarr(named) => named.client.config_raw(section, deadline).await,
		}
	}

	async fn set_config(
		&self,
		permit: &WritePermit,
		section: ConfigSection,
		body: &Json,
		deadline: Instant,
	) -> Result<(), Error> {
		match self {
			Self::Sonarr(named) => {
				named
					.client
					.set_config(permit, section, body, deadline)
					.await
			}
			Self::Radarr(named) => {
				named
					.client
					.set_config(permit, section, body, deadline)
					.await
			}
		}
	}

	async fn indexers(&self, deadline: Instant) -> Result<Vec<Json>, Error> {
		match self {
			Self::Sonarr(named) => named.client.indexers_raw(deadline).await,
			Self::Radarr(named) => named.client.indexers_raw(deadline).await,
		}
	}

	async fn update_indexer(
		&self,
		permit: &WritePermit,
		id: i64,
		body: &Json,
		deadline: Instant,
	) -> Result<(), Error> {
		match self {
			Self::Sonarr(named) => {
				named
					.client
					.update_indexer(permit, id, body, deadline)
					.await
			}
			Self::Radarr(named) => {
				named
					.client
					.update_indexer(permit, id, body, deadline)
					.await
			}
		}
	}

	async fn create_indexer(
		&self,
		permit: &WritePermit,
		body: &Json,
		deadline: Instant,
	) -> Result<Option<i64>, Error> {
		match self {
			Self::Sonarr(named) => named.client.create_indexer(permit, body, deadline).await,
			Self::Radarr(named) => named.client.create_indexer(permit, body, deadline).await,
		}
	}

	async fn notifications(&self, deadline: Instant) -> Result<Vec<Json>, Error> {
		match self {
			Self::Sonarr(named) => named.client.notifications_raw(deadline).await,
			Self::Radarr(named) => named.client.notifications_raw(deadline).await,
		}
	}

	async fn profiles(&self, deadline: Instant) -> Result<Vec<Json>, Error> {
		match self {
			Self::Sonarr(named) => named.client.quality_profiles_raw(deadline).await,
			Self::Radarr(named) => named.client.quality_profiles_raw(deadline).await,
		}
	}

	async fn tags(&self, deadline: Instant) -> Result<Vec<Json>, Error> {
		match self {
			Self::Sonarr(named) => named.client.tags_raw(deadline).await,
			Self::Radarr(named) => named.client.tags_raw(deadline).await,
		}
	}

	async fn root_folders(&self, deadline: Instant) -> Result<Vec<String>, Error> {
		let folders = match self {
			Self::Sonarr(named) => named.client.root_folders(deadline).await?,
			Self::Radarr(named) => named.client.root_folders(deadline).await?,
		};
		Ok(folders
			.iter()
			.filter_map(|folder| folder.path.clone())
			.collect())
	}

	/// What is on which profile, by the profile's id.
	async fn members(&self, deadline: Instant) -> Result<Vec<(MemberKind, i64, i64)>, Error> {
		Ok(match self {
			Self::Sonarr(named) => named
				.client
				.series(deadline)
				.await?
				.iter()
				.map(|series| (MemberKind::Series, series.id, series.quality_profile_id))
				.collect(),
			Self::Radarr(named) => named
				.client
				.movies(deadline)
				.await?
				.iter()
				.map(|movie| (MemberKind::Movie, movie.id, movie.quality_profile_id))
				.collect(),
		})
	}

	async fn register_webhook(
		&self,
		permit: &WritePermit,
		url: &str,
		deadline: Instant,
	) -> Result<(), Error> {
		match self {
			Self::Sonarr(named) => {
				named
					.client
					.register_webhook(permit, WEBHOOK_NAME, url, deadline)
					.await
			}
			Self::Radarr(named) => {
				named
					.client
					.register_webhook(permit, WEBHOOK_NAME, url, deadline)
					.await
			}
		}
	}

	async fn grab(
		&self,
		permit: &WritePermit,
		guid: &str,
		indexer_id: i64,
		deadline: Instant,
	) -> Result<(), Error> {
		match self {
			Self::Sonarr(named) => {
				named
					.client
					.grab_release(permit, guid, indexer_id, deadline)
					.await
			}
			Self::Radarr(named) => {
				named
					.client
					.grab_release(permit, guid, indexer_id, deadline)
					.await
			}
		}
	}

	async fn queue_titles(&self, deadline: Instant) -> Result<BTreeSet<String>, Error> {
		Ok(match self {
			Self::Sonarr(named) => named
				.client
				.queue(deadline)
				.await?
				.records
				.iter()
				.filter_map(|item| item.title.clone())
				.collect(),
			Self::Radarr(named) => named
				.client
				.queue(deadline)
				.await?
				.records
				.iter()
				.filter_map(|item| item.title.clone())
				.collect(),
		})
	}
}

/// Words for an error that never quote the app's answer.
fn said(error: &Error) -> String {
	let class = match error.class() {
		ErrorClass::Timeout => "it did not answer in time",
		ErrorClass::Reset | ErrorClass::Connect => "it could not be reached",
		ErrorClass::Auth => "it refused octarr's key",
		ErrorClass::Status => "it answered with an error",
		ErrorClass::Decode => "its answer could not be read",
		ErrorClass::BreakerOpen => "octarr is giving it a rest after failures",
		ErrorClass::Throttled => "it asked octarr to slow down",
		ErrorClass::Unsupported => "it can't do that",
		ErrorClass::Invalid => "the request was refused before it was sent",
	};
	class.to_owned()
}

fn fleet_error(error: &Error) -> FleetError {
	let message = said(error);
	if matches!(
		error.class(),
		ErrorClass::Invalid
			| ErrorClass::BreakerOpen
			| ErrorClass::Connect
			| ErrorClass::Unsupported
	) {
		FleetError::not_sent(message)
	} else {
		FleetError::new(message)
	}
}

/// The Sonarr enum values of an indexer's failing-download reasons, in the document's words.
fn fail_reason(value: &Json) -> Option<String> {
	match value {
		Json::Number(number) => number
			.as_u64()
			.and_then(|at| usize::try_from(at).ok())
			.and_then(|at| FAIL_DOWNLOAD_VALUES.get(at))
			.map(|name| (*name).to_owned()),
		Json::String(text) => Some(text.clone()),
		_ => None,
	}
}

fn fail_number(name: &str) -> Option<Json> {
	FAIL_DOWNLOAD_VALUES
		.iter()
		.position(|known| *known == name)
		.map(Json::from)
}

/// The quality names a profile's items allow, groups opened.
fn allowed_names(items: &[Json], allowed: &mut BTreeSet<String>) {
	for item in items {
		if item.get("allowed").and_then(Json::as_bool) == Some(true) {
			if let Some(name) = item
				.get("quality")
				.and_then(|quality| quality.get("name"))
				.or_else(|| item.get("name"))
				.and_then(Json::as_str)
			{
				allowed.insert(name.to_owned());
			}
			if let Some(inner) = item.get("items").and_then(Json::as_array) {
				for quality in inner {
					if let Some(name) = quality
						.get("quality")
						.and_then(|quality| quality.get("name"))
						.and_then(Json::as_str)
					{
						allowed.insert(name.to_owned());
					}
				}
			}
		}
	}
}

/// A profile's allowed qualities and custom-format scores, from its record.
fn profile_live(profile: &Json) -> Option<(i64, ProfileLive)> {
	let id = profile.get("id")?.as_i64()?;
	let name = profile.get("name")?.as_str()?.to_owned();
	let mut allowed = BTreeSet::new();
	allowed_names(
		profile
			.get("items")
			.and_then(Json::as_array)
			.map_or(&[][..], Vec::as_slice),
		&mut allowed,
	);
	let scores = profile
		.get("formatItems")
		.and_then(Json::as_array)
		.map_or_default(|items| {
			items
				.iter()
				.filter_map(|item| {
					Some((
						item.get("name")?.as_str()?.to_owned(),
						item.get("score")?.as_i64()?,
					))
				})
				.collect()
		});
	Some((
		id,
		ProfileLive {
			name,
			allowed,
			scores,
		},
	))
}

/// The declared keys of a JSON object, as desired-state values.
fn fields_of(object: &Json, keys: &[&str]) -> Fields {
	keys.iter()
		.filter_map(|key| {
			let value = object.get(*key)?;
			Some(((*key).to_owned(), value_of(value)?))
		})
		.collect()
}

impl TentacleFleet {
	async fn arr_live(&self, arr: &ArrClient, deadline: Instant) -> (ArrLive, Vec<String>) {
		let mut problems = Vec::new();
		let mut live = ArrLive::default();
		let name = arr.name().to_owned();
		match arr.config(ConfigSection::MediaManagement, deadline).await {
			Ok(config) => {
				for key in [
					keys::RECYCLE_BIN,
					keys::RECYCLE_BIN_CLEANUP_DAYS,
					keys::PROPERS_AND_REPACKS,
				] {
					if let Some(value) = config_field(key)
						.and_then(|field| config.get(field))
						.and_then(value_of)
					{
						live.settings.insert(key.to_owned(), value);
					}
				}
			}
			Err(error) => problems.push(format!("{name}'s media management: {}", said(&error))),
		}
		match arr.config(ConfigSection::DownloadClient, deadline).await {
			Ok(config) => {
				if let Some(value) = config
					.get("enableCompletedDownloadHandling")
					.and_then(value_of)
				{
					live.settings
						.insert(keys::COMPLETED_DOWNLOAD_HANDLING.to_owned(), value);
				}
			}
			Err(error) => problems.push(format!("{name}'s download handling: {}", said(&error))),
		}
		match arr.notifications(deadline).await {
			Ok(notifications) => {
				let registered = notifications.iter().any(|notification| {
					notification.get("name").and_then(Json::as_str) == Some(WEBHOOK_NAME)
				});
				live.settings
					.insert(keys::WEBHOOK.to_owned(), Value::Bool(registered));
			}
			Err(error) => problems.push(format!("{name}'s notifications: {}", said(&error))),
		}
		match arr.indexers(deadline).await {
			Ok(indexers) => {
				for indexer in indexers {
					let (Some(id), Some(indexer_name)) = (
						indexer.get("id").and_then(Json::as_u64),
						indexer.get("name").and_then(Json::as_str),
					) else {
						continue;
					};
					let mut settings = Fields::new();
					if let Some(reasons) = paths::get(&indexer, "fields[name=failDownloads].value")
						.and_then(Json::as_array)
					{
						settings.insert(
							keys::INDEXER_FAIL_DOWNLOADS.to_owned(),
							Value::List(reasons.iter().filter_map(fail_reason).collect()),
						);
					}
					live.indexers.push(IndexerLive {
						id,
						name: indexer_name.to_owned(),
						settings,
					});
				}
			}
			Err(error) => problems.push(format!("{name}'s indexers: {}", said(&error))),
		}
		match arr.profiles(deadline).await {
			Ok(profiles) => {
				let profiles: BTreeMap<i64, ProfileLive> =
					profiles.iter().filter_map(profile_live).collect();
				match arr.members(deadline).await {
					Ok(members) => {
						live.members = members
							.into_iter()
							.filter_map(|(kind, id, profile)| {
								Some(Member {
									kind,
									id: u64::try_from(id).ok()?,
									profile: profiles.get(&profile)?.name.clone(),
								})
							})
							.collect();
					}
					Err(error) => problems.push(format!("{name}'s library: {}", said(&error))),
				}
				live.profiles = Some(profiles.into_values().collect());
			}
			Err(error) => problems.push(format!("{name}'s quality profiles: {}", said(&error))),
		}
		match arr.root_folders(deadline).await {
			Ok(folders) => live.root_folders = Some(folders),
			Err(error) => problems.push(format!("{name}'s root folders: {}", said(&error))),
		}
		(live, problems)
	}

	async fn profile_id(
		&self,
		arr: &ArrClient,
		name: &str,
		deadline: Instant,
	) -> Result<i64, FleetError> {
		arr.profiles(deadline)
			.await
			.map_err(|error| fleet_error(&error))?
			.iter()
			.filter_map(profile_live)
			.find(|(_, profile)| profile.name == name)
			.map(|(id, _)| id)
			.ok_or_else(|| FleetError::not_sent(format!("{} has no profile {name:?}", arr.name())))
	}

	async fn seerr_server(&self, arr: Arr, id: i64, deadline: Instant) -> Result<Json, FleetError> {
		self.seerr()?
			.server_settings_raw(server_kind(arr), deadline)
			.await
			.map_err(|error| fleet_error(&error))?
			.into_iter()
			.find(|server| server.get("id").and_then(Json::as_i64) == Some(id))
			.ok_or_else(|| FleetError::not_sent("the request app has no such server"))
	}

	async fn library_options(&self, item_id: &str, deadline: Instant) -> Result<Json, FleetError> {
		self.jellyfin()?
			.library_options_raw(deadline)
			.await
			.map_err(|error| fleet_error(&error))?
			.into_iter()
			.find(|(_, id, _)| id == item_id)
			.map(|(_, _, options)| options)
			.ok_or_else(|| FleetError::not_sent("Jellyfin has no such library"))
	}
}

const fn server_kind(arr: Arr) -> ServerKind {
	match arr {
		Arr::Sonarr => ServerKind::Sonarr,
		Arr::Radarr => ServerKind::Radarr,
	}
}

/// The field of a request app's server a normalized key is kept in.
fn seerr_field(key: &str) -> Option<&'static str> {
	match key {
		keys::DEFAULT_PROFILE => Some("activeProfileName"),
		keys::ROOT_FOLDER => Some("activeDirectory"),
		_ => None,
	}
}

fn same(have: Option<&Json>, want: &Json) -> bool {
	match (have, want) {
		(None | Some(Json::Null), Json::Null) => true,
		(Some(have), want) => have == want,
		(None, _) => false,
	}
}

fn section(name: &str) -> Option<ConfigSection> {
	match name {
		MEDIA_MANAGEMENT => Some(ConfigSection::MediaManagement),
		DOWNLOAD_CLIENT => Some(ConfigSection::DownloadClient),
		_ => None,
	}
}

impl Fleet for TentacleFleet {
	fn created(&self) -> Vec<ObjectKey> {
		std::mem::take(&mut *self.created.lock().unwrap_or_else(PoisonError::into_inner))
	}

	fn names(&self) -> AppNames {
		let first = |kind: octarr_core::apps::Kind| {
			self.apps
				.names()
				.into_iter()
				.find(|(of, _)| *of == kind)
				.map(|(_, name)| name.to_string())
		};
		AppNames {
			sonarr: first(octarr_core::apps::Kind::Sonarr),
			radarr: first(octarr_core::apps::Kind::Radarr),
			seerr: first(octarr_core::apps::Kind::Seerr),
			jellyfin: first(octarr_core::apps::Kind::Jellyfin),
			clients: self
				.apps
				.all::<QBittorrent>()
				.into_iter()
				.map(|named| named.name.to_string())
				.collect(),
			gluetun: first(octarr_core::apps::Kind::Gluetun),
		}
	}

	#[expect(
		clippy::too_many_lines,
		reason = "One read of every app the desired state names, each step short"
	)]
	fn live(&self, deadline: Instant) -> BoxFuture<'_, LiveRead> {
		Box::pin(async move {
			let mut read = LiveRead::default();
			let names = self.names();
			read.ids.clients.clone_from(&names.clients);

			for (kind, client) in [
				(ArrKind::Sonarr, self.arr(Arr::Sonarr).ok()),
				(ArrKind::Radarr, self.arr(Arr::Radarr).ok()),
			] {
				let Some(client) = client else {
					continue;
				};
				let (live, problems) = self.arr_live(&client, deadline).await;
				read.problems.extend(problems);
				read.state.arrs.insert(kind, live);
			}

			if let Ok(seerr) = self.seerr() {
				for arr in [Arr::Sonarr, Arr::Radarr] {
					match seerr.server_settings_raw(server_kind(arr), deadline).await {
						Ok(servers) => {
							let server = servers
								.iter()
								.find(|server| {
									server.get("isDefault").and_then(Json::as_bool) == Some(true)
								})
								.or_else(|| servers.first());
							let Some(server) = server else {
								continue;
							};
							if let Some(id) = server.get("id").and_then(Json::as_i64) {
								read.ids.seerr_servers.insert(arr.kind(), id);
							}
							let mut fields = Fields::new();
							for (key, field) in [
								(keys::DEFAULT_SERVER, "name"),
								(keys::DEFAULT_PROFILE, "activeProfileName"),
								(keys::ROOT_FOLDER, "activeDirectory"),
							] {
								if let Some(value) = server.get(field).and_then(value_of) {
									fields.insert(key.to_owned(), value);
								}
							}
							read.state.seerr.insert(arr.kind(), fields);
						}
						Err(error) => read.problems.push(format!(
							"the request app's {arr:?} servers: {}",
							said(&error)
						)),
					}
				}
			}

			if let Ok(jellyfin) = self.jellyfin() {
				let mut live = JellyfinLive::default();
				match jellyfin.library_options_raw(deadline).await {
					Ok(libraries) => {
						for (name, id, options) in libraries {
							live.libraries
								.insert(name.clone(), fields_of(&options, &LIBRARY_ENFORCEABLE));
							read.ids.libraries.insert(name, id);
						}
					}
					Err(error) => read
						.problems
						.push(format!("Jellyfin's libraries: {}", said(&error))),
				}
				match jellyfin.users(deadline).await {
					Ok(users) => {
						for user in users.iter() {
							let name = user.name.clone().unwrap_or_else(|| user.id.clone());
							match jellyfin.user_configuration_raw(&user.id, deadline).await {
								Ok(configuration) => {
									live.users.insert(
										name.clone(),
										fields_of(&configuration, &USER_ENFORCEABLE),
									);
									read.ids.users.insert(name, user.id.clone());
								}
								Err(error) => read.problems.push(format!(
									"a Jellyfin user's preferences: {}",
									said(&error)
								)),
							}
						}
					}
					Err(error) => read
						.problems
						.push(format!("Jellyfin's users: {}", said(&error))),
				}
				read.state.jellyfin = Some(live);
			}

			if let Some(client) = names.clients.first() {
				match self.client(client) {
					Ok(qbittorrent) => match qbittorrent.preferences_now(deadline).await {
						Ok(preferences) => {
							let mut settings = Fields::new();
							if let Some(limit) = preferences.max_active_downloads {
								settings.insert(
									keys::MAX_ACTIVE_DOWNLOADS.to_owned(),
									Value::Int(limit),
								);
							}
							if let Some(dont) = preferences.dont_count_slow_torrents {
								settings.insert(
									keys::DONT_COUNT_SLOW_TORRENTS.to_owned(),
									Value::Bool(dont),
								);
							}
							if let Some(patterns) = &preferences.excluded_file_names {
								settings.insert(
									keys::EXCLUDED_FILE_NAMES.to_owned(),
									Value::List(
										patterns
											.lines()
											.map(str::trim)
											.filter(|line| !line.is_empty())
											.map(str::to_owned)
											.collect(),
									),
								);
							}
							read.state.client = Some(ClientLive {
								interface: preferences.interface,
								settings,
							});
						}
						Err(error) => read
							.problems
							.push(format!("{client}'s preferences: {}", said(&error))),
					},
					Err(error) => read.problems.push(error.message),
				}
			}
			read
		})
	}

	fn vpn(&self, deadline: Instant) -> BoxFuture<'_, VpnRead> {
		Box::pin(async move {
			let tunnel = match self.apps.all::<Gluetun>().into_iter().next() {
				None => Tunnel::Absent,
				Some(gluetun) => match gluetun.client.vpn_status(deadline).await {
					Err(error) => Tunnel::Unreachable(said(&error)),
					Ok(status) => {
						let unknown_status = match &status {
							VpnStatus::Unknown(raw) => Some(sanitize_text(raw, false)),
							_ => None,
						};
						let forwarded_port = if matches!(status, VpnStatus::Running) {
							gluetun
								.client
								.forwarded_ports(deadline)
								.await
								.ok()
								.and_then(|ports| ports.port())
						} else {
							None
						};
						Tunnel::Up {
							running: matches!(status, VpnStatus::Running),
							unknown_status,
							forwarded_port,
						}
					}
				},
			};
			let mut clients = Vec::new();
			for named in self.apps.all::<QBittorrent>() {
				let client = match named.client.preferences_now(deadline).await {
					Ok(preferences) => ClientVpn {
						name: named.name.to_string(),
						reachable: true,
						listen_port: preferences.listen_port,
						interface: preferences.interface,
					},
					Err(_) => ClientVpn {
						name: named.name.to_string(),
						reachable: false,
						listen_port: None,
						interface: None,
					},
				};
				clients.push(client);
			}
			VpnRead { tunnel, clients }
		})
	}

	fn contracts(&self, deadline: Instant) -> BoxFuture<'_, Vec<ContractRead>> {
		Box::pin(async move {
			let mut reads = Vec::new();
			let read = |app: &str, kind: &str, health: octarr_tentacles::health::Health| {
				let drift = match &health.contract {
					ContractStatus::Drift(drift) => drift
						.iter()
						.map(|drift| {
							sanitize_text(
								&format!(
									"its {} is {} where octarr expects {}",
									drift.what, drift.found, drift.expected
								),
								false,
							)
						})
						.collect(),
					ContractStatus::Ok | ContractStatus::Unknown => Vec::new(),
				};
				ContractRead {
					app: app.to_owned(),
					kind: kind.to_owned(),
					version: health.version,
					drift,
					unknown: Vec::new(),
				}
			};
			for named in self.apps.all::<Sonarr>() {
				reads.push(read(
					&named.name,
					"sonarr",
					named.client.probe(deadline).await,
				));
			}
			for named in self.apps.all::<Radarr>() {
				reads.push(read(
					&named.name,
					"radarr",
					named.client.probe(deadline).await,
				));
			}
			for named in self.apps.all::<QBittorrent>() {
				reads.push(read(
					&named.name,
					"qbittorrent",
					named.client.probe(deadline).await,
				));
			}
			for named in self.apps.all::<Gluetun>() {
				let mut contract = read(&named.name, "gluetun", named.client.probe(deadline).await);
				if let Ok(VpnStatus::Unknown(raw)) = named.client.vpn_status(deadline).await {
					contract.unknown.push(sanitize_text(&raw, false));
				}
				reads.push(contract);
			}
			for named in self.apps.all::<Seerr>() {
				reads.push(read(
					&named.name,
					"seerr",
					named.client.probe(deadline).await,
				));
			}
			for named in self.apps.all::<Jellyfin>() {
				reads.push(read(
					&named.name,
					"jellyfin",
					named.client.probe(deadline).await,
				));
			}
			reads
		})
	}

	fn health(&self, deadline: Instant) -> BoxFuture<'_, Vec<HealthRead>> {
		Box::pin(async move {
			let mut reads = Vec::new();
			let refused = |health: &octarr_tentacles::health::Health| {
				health
					.last_error
					.as_ref()
					.is_some_and(|error| error.class == ErrorClass::Auth)
			};
			let mut note = |app: &str, health: &octarr_tentacles::health::Health| {
				if refused(health) {
					reads.push(HealthRead {
						app: app.to_owned(),
						problems: vec![(
							Cause::CredentialRotated,
							"it no longer accepts the key octarr holds".to_owned(),
						)],
					});
				}
			};
			for named in self.apps.all::<Sonarr>() {
				note(&named.name, &named.client.health());
			}
			for named in self.apps.all::<Radarr>() {
				note(&named.name, &named.client.health());
			}
			for named in self.apps.all::<QBittorrent>() {
				note(&named.name, &named.client.health());
			}
			for named in self.apps.all::<Prowlarr>() {
				let mut problems = Vec::new();
				if let Ok(statuses) = named.client.indexer_statuses(deadline).await {
					for status in statuses
						.iter()
						.filter(|status| status.disabled_till.is_some())
					{
						problems.push((
							Cause::IndexerUnavailable,
							format!("indexer {} is resting after failures", status.indexer_id),
						));
					}
				}
				if let Ok(checks) = named.client.health_checks(deadline).await {
					for check in checks.iter() {
						if matches!(
							check.result,
							octarr_tentacles::prowlarr::HealthCheckResult::Error
								| octarr_tentacles::prowlarr::HealthCheckResult::Warning
						) {
							problems.push((
								Cause::AppHealthIssue,
								sanitize_text(
									check.message.as_deref().unwrap_or("a health check failed"),
									false,
								),
							));
						}
					}
				}
				if refused(&named.client.health()) {
					problems.push((
						Cause::CredentialRotated,
						"it no longer accepts the key octarr holds".to_owned(),
					));
				}
				if !problems.is_empty() {
					reads.push(HealthRead {
						app: named.name.to_string(),
						problems,
					});
				}
			}
			for named in self
				.apps
				.all::<octarr_tentacles::flaresolverr::FlareSolverr>()
			{
				let health = named.client.health();
				if health.last_error.is_some() && !health.reachable {
					reads.push(HealthRead {
						app: named.name.to_string(),
						problems: vec![(
							Cause::ChallengeProxyFailing,
							"the challenge proxy does not answer".to_owned(),
						)],
					});
				}
			}
			reads
		})
	}

	fn watched(&self, revision: u64, deadline: Instant) -> BoxFuture<'_, Watched> {
		Box::pin(async move {
			let mut watched = Watched::new(revision);
			for client in [self.arr(Arr::Sonarr).ok(), self.arr(Arr::Radarr).ok()]
				.into_iter()
				.flatten()
			{
				let app = client.name().to_owned();
				let lists = [
					(ObjectKind::Indexer, client.indexers(deadline).await),
					(ObjectKind::QualityProfile, client.profiles(deadline).await),
					(ObjectKind::Tag, client.tags(deadline).await),
				];
				for (kind, list) in lists {
					record_list(&mut watched, &app, kind, list);
				}
				if let ArrClient::Sonarr(named) = &client {
					let list = named.client.release_profiles_raw(deadline).await;
					record_list(&mut watched, &app, ObjectKind::ReleaseProfile, list);
				}
				match client
					.config(ConfigSection::MediaManagement, deadline)
					.await
				{
					Ok(config) => {
						watched.read(&app, ObjectKind::MediaManagement, Completeness::Complete);
						watched.whole(
							ObjectKey::new(&app, ObjectKind::MediaManagement, MEDIA_MANAGEMENT),
							&config,
						);
					}
					Err(_) => watched.read(&app, ObjectKind::MediaManagement, Completeness::Failed),
				}
			}
			for named in self.apps.all::<QBittorrent>() {
				match named.client.preferences_now(deadline).await {
					Ok(preferences) => {
						watched.read(
							&named.name,
							ObjectKind::ClientPreferences,
							Completeness::Complete,
						);
						watched.whole(
							ObjectKey::new(
								named.name.to_string(),
								ObjectKind::ClientPreferences,
								PREFERENCES_ID,
							),
							&Json::Object(preferences.raw),
						);
					}
					Err(_) => watched.read(
						&named.name,
						ObjectKind::ClientPreferences,
						Completeness::Failed,
					),
				}
			}
			watched
		})
	}

	#[expect(
		clippy::too_many_lines,
		reason = "One arm per write the healer makes; each reads, changes and sends one record"
	)]
	fn apply<'a>(
		&'a self,
		write: &'a FleetWrite,
		permit: &'a WritePermit,
		deadline: Instant,
	) -> BoxFuture<'a, Result<(), FleetError>> {
		Box::pin(async move {
			let failed = |error: Error| fleet_error(&error);
			match write {
				FleetWrite::ClientPreferences {
					client,
					bind_tunnel,
					listen_port,
					max_active_downloads,
					dont_count_slow_torrents,
					excluded_file_names,
				} => {
					let mut change = PreferenceChange::new();
					if *bind_tunnel {
						change = change.bind_tunnel();
					}
					if let Some(port) = listen_port {
						change = change.listen_port(*port);
					}
					if let Some(limit) = max_active_downloads {
						change = change.max_active_downloads(*limit);
					}
					if let Some(dont) = dont_count_slow_torrents {
						change = change.dont_count_slow_torrents(*dont);
					}
					if let Some(patterns) = excluded_file_names {
						change = change.excluded_file_names(patterns.clone());
					}
					self.client(client)?
						.set_preferences(permit, &change, deadline)
						.await
						.map_err(failed)
				}
				FleetWrite::SpeedLimits {
					client,
					download,
					upload,
				} => self
					.client(client)?
					.set_speed_limits(permit, *download, *upload, deadline)
					.await
					.map_err(failed),
				FleetWrite::AltSpeeds { client, on } => self
					.client(client)?
					.set_alternative_speeds(permit, *on, deadline)
					.await
					.map_err(failed),
				FleetWrite::ArrSetting { arr, key, value } => {
					let client = self.arr(*arr)?;
					let Some(field) = config_field(key) else {
						return Err(FleetError::not_sent(format!("octarr does not write {key}")));
					};
					let Some(section_kind) = section(section_of(key)) else {
						return Err(FleetError::not_sent("no such settings section"));
					};
					let mut body = client
						.config(section_kind, deadline)
						.await
						.map_err(failed)?;
					if !paths::set(&mut body, field, Some(value.clone())) {
						return Err(FleetError::not_sent("the settings have no such field"));
					}
					client
						.set_config(permit, section_kind, &body, deadline)
						.await
						.map_err(failed)
				}
				FleetWrite::ConfigFields {
					arr,
					section: name,
					fields,
				} => {
					let client = self.arr(*arr)?;
					let section_kind = section(name)
						.ok_or_else(|| FleetError::not_sent("no such settings section"))?;
					let mut body = client
						.config(section_kind, deadline)
						.await
						.map_err(failed)?;
					for (path, value) in fields {
						if !paths::set(&mut body, path, Some(value.clone())) {
							return Err(FleetError::not_sent(format!(
								"the settings have no field {path}"
							)));
						}
					}
					client
						.set_config(permit, section_kind, &body, deadline)
						.await
						.map_err(failed)
				}
				FleetWrite::IndexerSetting {
					arr,
					id,
					key,
					value,
				} => {
					let client = self.arr(*arr)?;
					let mut indexer = indexer_of(&client, *id, deadline).await?;
					if key != keys::INDEXER_FAIL_DOWNLOADS {
						return Err(FleetError::not_sent(format!("octarr does not write {key}")));
					}
					let reasons: Vec<Json> = value.as_array().map_or_default(|names| {
						names
							.iter()
							.filter_map(Json::as_str)
							.filter_map(fail_number)
							.collect()
					});
					if !paths::set(
						&mut indexer,
						"fields[name=failDownloads].value",
						Some(Json::Array(reasons)),
					) {
						return Err(FleetError::not_sent("the indexer has no such field"));
					}
					client
						.update_indexer(permit, *id, &indexer, deadline)
						.await
						.map_err(failed)
				}
				FleetWrite::IndexerFields { arr, id, fields } => {
					let client = self.arr(*arr)?;
					let mut indexer = indexer_of(&client, *id, deadline).await?;
					for (path, value) in fields {
						let value = (!value.is_null()).then(|| value.clone());
						if !paths::set(&mut indexer, path, value) {
							return Err(FleetError::not_sent(format!(
								"the indexer has no field {path}"
							)));
						}
					}
					client
						.update_indexer(permit, *id, &indexer, deadline)
						.await
						.map_err(failed)
				}
				FleetWrite::RecreateIndexer { arr, payload } => {
					let client = self.arr(*arr)?;
					let created = client
						.create_indexer(permit, payload, deadline)
						.await
						.map_err(failed)?;
					if let Some(id) = created {
						self.created
							.lock()
							.unwrap_or_else(PoisonError::into_inner)
							.push(super::changes::created_key(client.name(), id));
					}
					Ok(())
				}
				FleetWrite::MoveToProfile {
					arr,
					item,
					id,
					profile,
				} => {
					let client = self.arr(*arr)?;
					let profile_id = self.profile_id(&client, profile, deadline).await?;
					match (&client, item) {
						(ArrClient::Sonarr(named), Item::Series) => named
							.client
							.set_series_profile(permit, *id, profile_id, deadline)
							.await
							.map_err(failed),
						(ArrClient::Radarr(named), Item::Movie) => named
							.client
							.set_movie_profile(permit, *id, profile_id, deadline)
							.await
							.map_err(failed),
						_ => Err(FleetError::not_sent("that media manager has no such item")),
					}
				}
				FleetWrite::RegisterWebhook { arr } => {
					let client = self.arr(*arr)?;
					let Some(base) = &self.webhook_url else {
						return Err(FleetError::not_sent(
							"no address for octarr's webhook is configured",
						));
					};
					let url = format!(
						"{}/api/v1/healer/webhooks/{}",
						base.trim_end_matches('/'),
						client.name()
					);
					client
						.register_webhook(permit, &url, deadline)
						.await
						.map_err(failed)
				}
				FleetWrite::SeerrDefault {
					arr,
					server_id,
					key,
					value,
				} => {
					let mut changes = Map::new();
					match key.as_str() {
						keys::DEFAULT_PROFILE => {
							let name = value.as_str().ok_or_else(|| {
								FleetError::not_sent("a profile is named by text")
							})?;
							let client = self.arr(*arr)?;
							let id = self.profile_id(&client, name, deadline).await?;
							changes.insert("activeProfileId".to_owned(), Json::from(id));
							changes.insert("activeProfileName".to_owned(), Json::from(name));
						}
						keys::ROOT_FOLDER => {
							changes.insert("activeDirectory".to_owned(), value.clone());
						}
						_ => {
							return Err(FleetError::not_sent(format!(
								"octarr does not write the request app's {key}"
							)));
						}
					}
					self.seerr()?
						.set_server_defaults(
							permit,
							server_kind(*arr),
							*server_id,
							&changes,
							deadline,
						)
						.await
						.map_err(failed)
				}
				FleetWrite::LibraryOption {
					item_id,
					key,
					value,
					..
				} => {
					let mut options = self.library_options(item_id, deadline).await?;
					if !paths::set(&mut options, key, Some(value.clone())) {
						return Err(FleetError::not_sent("the library has no such option"));
					}
					self.jellyfin()?
						.set_library_options(permit, item_id, &options, deadline)
						.await
						.map_err(failed)
				}
				FleetWrite::UserPreference {
					user_id,
					key,
					value,
					if_unset,
					..
				} => {
					let jellyfin = self.jellyfin()?;
					let mut configuration = jellyfin
						.user_configuration_raw(user_id, deadline)
						.await
						.map_err(failed)?;
					let current = configuration.get(key.as_str()).and_then(value_of);
					// A preference the user set since it was read is theirs: it is never
					// overwritten by a value meant only for where none is set
					if *if_unset && current.is_some_and(|current| !current.is_unset()) {
						return Err(FleetError::not_sent(
							"the user set this preference themselves since it was read",
						));
					}
					if !paths::set(&mut configuration, key, Some(value.clone())) {
						return Err(FleetError::not_sent("the user has no such preference"));
					}
					jellyfin
						.set_user_configuration(permit, user_id, &configuration, deadline)
						.await
						.map_err(failed)
				}
				FleetWrite::GrabRelease {
					arr,
					guid,
					indexer_id,
					..
				} => self
					.arr(*arr)?
					.grab(permit, guid, *indexer_id, deadline)
					.await
					.map_err(failed),
			}
		})
	}

	#[expect(
		clippy::too_many_lines,
		reason = "One arm per write the healer makes, each a read of what it set"
	)]
	fn landed<'a>(
		&'a self,
		write: &'a FleetWrite,
		deadline: Instant,
	) -> BoxFuture<'a, Result<bool, FleetError>> {
		Box::pin(async move {
			let failed = |error: Error| fleet_error(&error);
			match write {
				FleetWrite::ClientPreferences {
					client,
					bind_tunnel,
					listen_port,
					max_active_downloads,
					dont_count_slow_torrents,
					excluded_file_names,
				} => {
					let now = self
						.client(client)?
						.preferences_now(deadline)
						.await
						.map_err(failed)?;
					Ok(
						(!bind_tunnel || now.interface.as_deref() == Some(TUNNEL_INTERFACE))
							&& listen_port.is_none_or(|port| now.listen_port == Some(port))
							&& max_active_downloads.is_none_or(|limit| {
								now.max_active_downloads == Some(i64::from(limit))
							})
							&& dont_count_slow_torrents
								.is_none_or(|dont| now.dont_count_slow_torrents == Some(dont))
							&& excluded_file_names.as_ref().is_none_or(|patterns| {
								now.excluded_file_names.as_deref().unwrap_or_default() == patterns
							}),
					)
				}
				FleetWrite::SpeedLimits {
					client,
					download,
					upload,
				} => {
					let now = self
						.client(client)?
						.preferences_now(deadline)
						.await
						.map_err(failed)?;
					Ok(now.download_limit == *download && now.upload_limit == *upload)
				}
				FleetWrite::AltSpeeds { client, on } => {
					let status = self.client(client)?.status(deadline).await;
					Ok(status.alternative_speeds == Some(*on))
				}
				FleetWrite::ArrSetting { arr, key, value } => {
					let client = self.arr(*arr)?;
					let (Some(field), Some(section_kind)) =
						(config_field(key), section(section_of(key)))
					else {
						return Ok(false);
					};
					let body = client
						.config(section_kind, deadline)
						.await
						.map_err(failed)?;
					Ok(same(paths::get(&body, field), value))
				}
				FleetWrite::ConfigFields {
					arr,
					section: name,
					fields,
				} => {
					let client = self.arr(*arr)?;
					let Some(section_kind) = section(name) else {
						return Ok(false);
					};
					let body = client
						.config(section_kind, deadline)
						.await
						.map_err(failed)?;
					Ok(fields
						.iter()
						.all(|(path, value)| same(paths::get(&body, path), value)))
				}
				FleetWrite::IndexerSetting { arr, id, value, .. } => {
					let client = self.arr(*arr)?;
					let indexer = indexer_of(&client, *id, deadline).await?;
					let have: BTreeSet<String> =
						paths::get(&indexer, "fields[name=failDownloads].value")
							.and_then(Json::as_array)
							.map_or_default(|reasons| {
								reasons.iter().filter_map(fail_reason).collect()
							});
					let want: BTreeSet<String> = value.as_array().map_or_default(|names| {
						names
							.iter()
							.filter_map(Json::as_str)
							.map(str::to_owned)
							.collect()
					});
					Ok(have == want)
				}
				FleetWrite::IndexerFields { arr, id, fields } => {
					let client = self.arr(*arr)?;
					let indexer = indexer_of(&client, *id, deadline).await?;
					Ok(fields
						.iter()
						.all(|(path, value)| same(paths::get(&indexer, path), value)))
				}
				FleetWrite::RecreateIndexer { arr, payload } => {
					let client = self.arr(*arr)?;
					let name = payload.get("name").and_then(Json::as_str);
					Ok(client
						.indexers(deadline)
						.await
						.map_err(failed)?
						.iter()
						.any(|indexer| indexer.get("name").and_then(Json::as_str) == name))
				}
				FleetWrite::MoveToProfile {
					arr,
					item,
					id,
					profile,
				} => {
					let client = self.arr(*arr)?;
					let profile_id = self.profile_id(&client, profile, deadline).await?;
					let kind = match item {
						Item::Series => MemberKind::Series,
						Item::Movie => MemberKind::Movie,
					};
					Ok(client
						.members(deadline)
						.await
						.map_err(failed)?
						.contains(&(kind, *id, profile_id)))
				}
				FleetWrite::RegisterWebhook { arr } => Ok(self
					.arr(*arr)?
					.notifications(deadline)
					.await
					.map_err(failed)?
					.iter()
					.any(|notification| {
						notification.get("name").and_then(Json::as_str) == Some(WEBHOOK_NAME)
					})),
				FleetWrite::SeerrDefault {
					arr,
					server_id,
					key,
					value,
				} => {
					let server = self.seerr_server(*arr, *server_id, deadline).await?;
					Ok(seerr_field(key).is_some_and(|field| same(server.get(field), value)))
				}
				FleetWrite::LibraryOption {
					item_id,
					key,
					value,
					..
				} => {
					let options = self.library_options(item_id, deadline).await?;
					Ok(same(options.get(key.as_str()), value))
				}
				FleetWrite::UserPreference {
					user_id,
					key,
					value,
					..
				} => {
					let configuration = self
						.jellyfin()?
						.user_configuration_raw(user_id, deadline)
						.await
						.map_err(failed)?;
					Ok(same(configuration.get(key.as_str()), value))
				}
				FleetWrite::GrabRelease { arr, title, .. } => {
					if title.is_empty() {
						return Ok(false);
					}
					Ok(self
						.arr(*arr)?
						.queue_titles(deadline)
						.await
						.map_err(failed)?
						.contains(title))
				}
			}
		})
	}

	fn replacement<'a>(
		&'a self,
		write: &'a FleetWrite,
		deadline: Instant,
	) -> BoxFuture<'a, Result<Replacement, FleetError>> {
		Box::pin(async move {
			let FleetWrite::GrabRelease { arr, item, .. } = write else {
				return Ok(Replacement::default());
			};
			// The grab fetches the whole release: every episode it holds is what it may replace,
			// not only the ones it was asked for
			let touched = write.touched();
			let failed = |error: Error| fleet_error(&error);
			let client = self.arr(*arr)?;
			let recycle_bin = client
				.config(ConfigSection::MediaManagement, deadline)
				.await
				.map_err(failed)?
				.get("recycleBin")
				.and_then(Json::as_str)
				.is_some_and(|bin| !bin.trim().is_empty());
			let replaces = replaced_files(&client, item, &touched, deadline).await?;
			let summary = if replaces.is_empty() {
				"Fills a gap; replaces no file".to_owned()
			} else {
				format!("Replaces {} file(s) in the library", replaces.len())
			};
			Ok(Replacement {
				summary: Some(summary),
				replaces,
				recycle_bin,
				downgrade: false,
			})
		})
	}

	fn releases(&self, limit: usize, deadline: Instant) -> BoxFuture<'_, ReleaseRead> {
		Box::pin(async move {
			let mut read = ReleaseRead::default();
			if let Some(sonarr) = self.sonarr() {
				sonarr_releases(&sonarr, limit, deadline, &mut read).await;
			}
			if let Some(radarr) = self.radarr() {
				radarr_releases(&radarr, limit, deadline, &mut read).await;
			}
			read
		})
	}

	fn imported<'a>(
		&'a self,
		write: &'a FleetWrite,
		deadline: Instant,
	) -> BoxFuture<'a, Result<Vec<Imported>, FleetError>> {
		Box::pin(async move {
			let FleetWrite::GrabRelease {
				arr,
				item,
				episodes,
				..
			} = write
			else {
				return Ok(Vec::new());
			};
			let failed = |error: Error| fleet_error(&error);
			let client = self.arr(*arr)?;
			let info = |media: Option<&octarr_tentacles::sonarr::MediaInfo>| {
				media.map(|media| ArrMediaInfo {
					audio_languages: media.audio_languages.clone().unwrap_or_default(),
					audio_stream_count: u32::try_from(media.audio_stream_count).ok(),
					#[expect(
						clippy::cast_possible_truncation,
						clippy::cast_sign_loss,
						reason = "A channel count such as 5.1 is rounded down to a small whole number"
					)]
					audio_channels: Some(media.audio_channels.max(0.0).floor() as u32),
					subtitles: media.subtitles.clone().unwrap_or_default(),
					run_time: media.run_time.clone().unwrap_or_default(),
				})
			};
			match (&client, parse_item(item)) {
				(ArrClient::Sonarr(named), Some(("series", series))) => {
					let all = named
						.client
						.episodes(series, deadline)
						.await
						.map_err(failed)?;
					let files = named
						.client
						.episode_files(series, deadline)
						.await
						.map_err(failed)?;
					Ok(all
						.iter()
						.filter(|episode| episodes.contains(&episode.id))
						.filter(|episode| episode.episode_file_id > 0)
						.map(|episode| Imported {
							owner: episode.id,
							info: files
								.iter()
								.find(|file| file.id == episode.episode_file_id)
								.and_then(|file| info(file.media_info.as_ref())),
						})
						.collect())
				}
				(ArrClient::Radarr(named), Some(("movie", movie))) => Ok(named
					.client
					.movie_files(movie, deadline)
					.await
					.map_err(failed)?
					.iter()
					.map(|file| Imported {
						owner: movie,
						info: info(file.media_info.as_ref()),
					})
					.collect()),
				_ => Err(FleetError::not_sent("the grab names no item octarr knows")),
			}
		})
	}
}

/// `series:<id>` or `movie:<id>`.
pub(crate) fn parse_item(item: &str) -> Option<(&str, i64)> {
	let (kind, id) = item.split_once(':')?;
	Some((kind, id.parse().ok()?))
}

async fn indexer_of(client: &ArrClient, id: i64, deadline: Instant) -> Result<Json, FleetError> {
	client
		.indexers(deadline)
		.await
		.map_err(|error| fleet_error(&error))?
		.into_iter()
		.find(|indexer| indexer.get("id").and_then(Json::as_i64) == Some(id))
		.ok_or_else(|| FleetError::not_sent(format!("{} has no indexer {id}", client.name())))
}

async fn replaced_files(
	client: &ArrClient,
	item: &str,
	episodes: &[i64],
	deadline: Instant,
) -> Result<Vec<Replaced>, FleetError> {
	let failed = |error: Error| fleet_error(&error);
	let replaced = |name: Option<String>, size: i64| Replaced {
		kind: Replaced::LIBRARY_FILE.to_owned(),
		name: name.unwrap_or_else(|| "a file".to_owned()),
		size: u64::try_from(size).ok(),
	};
	match (client, parse_item(item)) {
		(ArrClient::Sonarr(named), Some(("series", series))) => {
			let all = named
				.client
				.episodes(series, deadline)
				.await
				.map_err(failed)?;
			let files = named
				.client
				.episode_files(series, deadline)
				.await
				.map_err(failed)?;
			let held: BTreeSet<i64> = all
				.iter()
				.filter(|episode| episodes.contains(&episode.id) && episode.episode_file_id > 0)
				.map(|episode| episode.episode_file_id)
				.collect();
			Ok(files
				.iter()
				.filter(|file| held.contains(&file.id))
				.map(|file| replaced(file.relative_path.clone(), file.size))
				.collect())
		}
		(ArrClient::Radarr(named), Some(("movie", movie))) => Ok(named
			.client
			.movie_files(movie, deadline)
			.await
			.map_err(failed)?
			.iter()
			.map(|file| replaced(file.relative_path.clone(), file.size))
			.collect()),
		_ => Err(FleetError::not_sent("the grab names no item octarr knows")),
	}
}

fn record_list(watched: &mut Watched, app: &str, kind: ObjectKind, list: Result<Vec<Json>, Error>) {
	match list {
		Ok(objects) => {
			watched.read(app, kind, Completeness::Complete);
			for object in objects {
				let Some(id) = object.get("id").and_then(Json::as_i64) else {
					continue;
				};
				watched.whole(ObjectKey::new(app, kind, id.to_string()), &object);
			}
		}
		Err(_) => watched.read(app, kind, Completeness::Failed),
	}
}

/// Whether a media manager keeps replaced files, read from its media management.
async fn recycle_bin(client: &ArrClient, deadline: Instant) -> bool {
	client
		.config(ConfigSection::MediaManagement, deadline)
		.await
		.ok()
		.and_then(|config| {
			config
				.get("recycleBin")
				.and_then(Json::as_str)
				.map(|bin| !bin.trim().is_empty())
		})
		.unwrap_or(false)
}

fn minutes(runtime: i64) -> Option<u32> {
	u32::try_from(runtime).ok().filter(|minutes| *minutes > 0)
}

async fn sonarr_releases(
	named: &Named<Sonarr>,
	limit: usize,
	deadline: Instant,
	read: &mut ReleaseRead,
) {
	let app = named.name.to_string();
	let client = ArrClient::Sonarr(named.clone());
	let (series, missing) = match (
		named.client.series(deadline).await,
		named.client.wanted_missing(deadline).await,
	) {
		(Ok(series), Ok(missing)) => (series, missing),
		(Err(error), _) | (_, Err(error)) => {
			read.problems
				.push(format!("{app}'s wanted list: {}", said(&error)));
			return;
		}
	};
	for show in series.iter() {
		read.shows.push(ShowRead {
			app: app.clone(),
			id: show.id,
			title: show.title.clone(),
			tvdb_id: u32::try_from(show.tvdb_id).ok().filter(|id| *id > 0),
			runtime_minutes: minutes(show.runtime),
		});
	}
	let version = named
		.client
		.system_status(deadline)
		.await
		.ok()
		.map(|status| status.version);
	let recycle_bin = recycle_bin(&client, deadline).await;
	// One search per series and season: a season search offers the episodes and the packs
	let mut groups: BTreeMap<(i64, i64), Vec<i64>> = BTreeMap::new();
	for episode in &missing.records {
		groups
			.entry((episode.series_id, episode.season_number))
			.or_default()
			.push(episode.id);
	}
	for ((series_id, season), episodes) in groups.into_iter().take(limit) {
		let Some(show) = series.iter().find(|show| show.id == series_id) else {
			continue;
		};
		let query = [
			("seriesId", series_id.to_string()),
			("seasonNumber", season.to_string()),
		];
		let releases = match named.client.releases_raw(&query, deadline).await {
			Ok(releases) => releases,
			Err(error) => {
				read.problems
					.push(format!("{app}'s release search: {}", said(&error)));
				continue;
			}
		};
		let released_at = missing
			.records
			.iter()
			.filter(|episode| episodes.contains(&episode.id))
			.filter_map(|episode| episode.air_date_utc)
			.map(octarr_tentacles::time::Timestamp::as_second)
			.min();
		read.items.push(ReleaseItem {
			arr: Arr::Sonarr,
			app: app.clone(),
			item: format!("series:{series_id}"),
			scope: format!("series:{series_id}/season:{season}"),
			season: Some(season),
			id: series_id,
			title: show.title.clone(),
			episodes,
			original_language: show
				.original_language
				.as_ref()
				.and_then(|language| language.name.clone()),
			runtime_minutes: minutes(show.runtime),
			released_at,
			recycle_bin,
			version: version.clone(),
			releases,
		});
	}
}

async fn radarr_releases(
	named: &Named<Radarr>,
	limit: usize,
	deadline: Instant,
	read: &mut ReleaseRead,
) {
	let app = named.name.to_string();
	let client = ArrClient::Radarr(named.clone());
	let missing = match named.client.wanted_missing(deadline).await {
		Ok(missing) => missing,
		Err(error) => {
			read.problems
				.push(format!("{app}'s wanted list: {}", said(&error)));
			return;
		}
	};
	let version = named
		.client
		.system_status(deadline)
		.await
		.ok()
		.map(|status| status.version);
	let recycle_bin = recycle_bin(&client, deadline).await;
	for movie in missing.records.iter().take(limit) {
		let query = [("movieId", movie.id.to_string())];
		let releases = match named.client.releases_raw(&query, deadline).await {
			Ok(releases) => releases,
			Err(error) => {
				read.problems
					.push(format!("{app}'s release search: {}", said(&error)));
				continue;
			}
		};
		read.items.push(ReleaseItem {
			arr: Arr::Radarr,
			app: app.clone(),
			item: format!("movie:{}", movie.id),
			scope: format!("movie:{}", movie.id),
			season: None,
			id: movie.id,
			title: movie.title.clone(),
			episodes: Vec::new(),
			original_language: movie
				.original_language
				.as_ref()
				.and_then(|language| language.name.clone()),
			runtime_minutes: None,
			released_at: movie
				.digital_release
				.or(movie.physical_release)
				.or(movie.in_cinemas)
				.map(octarr_tentacles::time::Timestamp::as_second),
			recycle_bin,
			version: version.clone(),
			releases,
		});
	}
}
