//! The requests every app's tentacle sent, as its audit counted them: every page and every
//! retry is one.

use std::collections::BTreeMap;

use octarr_core::apps::{AppClient, Apps};
use octarr_tentacles::bazarr::Bazarr;
use octarr_tentacles::flaresolverr::FlareSolverr;
use octarr_tentacles::gluetun::Gluetun;
use octarr_tentacles::health::Tentacle;
use octarr_tentacles::http::Traffic;
use octarr_tentacles::jellyfin::Jellyfin;
use octarr_tentacles::ntfy::Ntfy;
use octarr_tentacles::prowlarr::Prowlarr;
use octarr_tentacles::qbittorrent::QBittorrent;
use octarr_tentacles::radarr::Radarr;
use octarr_tentacles::seerr::Seerr;
use octarr_tentacles::sonarr::Sonarr;
use octarr_tentacles::transmission::Transmission;

/// What each app the healer reaches has been sent so far, by app name.
pub type Sent = BTreeMap<String, Traffic>;

fn add<T: AppClient + Tentacle>(apps: &Apps, sent: &mut Sent) {
	for one in apps.all::<T>() {
		sent.insert(one.name.to_string(), one.client.traffic());
	}
}

/// The counts of every app configured, the ones the healer only watches the health of
/// included: the VPN, the challenge solver and the notification channel.
#[must_use]
pub fn of(apps: &Apps) -> Sent {
	let mut sent = Sent::new();
	add::<Sonarr>(apps, &mut sent);
	add::<Radarr>(apps, &mut sent);
	add::<Prowlarr>(apps, &mut sent);
	add::<QBittorrent>(apps, &mut sent);
	add::<Transmission>(apps, &mut sent);
	add::<Seerr>(apps, &mut sent);
	add::<Jellyfin>(apps, &mut sent);
	add::<Bazarr>(apps, &mut sent);
	add::<FlareSolverr>(apps, &mut sent);
	add::<Gluetun>(apps, &mut sent);
	add::<Ntfy>(apps, &mut sent);
	sent
}

/// What was sent between `before` and `after`, by app, the apps that were sent nothing left
/// out. A count that went back, as after a restart of the counter, counts from zero.
#[must_use]
pub fn since(before: &Sent, after: &Sent) -> Sent {
	after
		.iter()
		.filter_map(|(name, now)| {
			let then = before.get(name).copied().unwrap_or_default();
			let step = |now: u64, then: u64| if now >= then { now - then } else { now };
			let delta = Traffic {
				reads: step(now.reads, then.reads),
				writes: step(now.writes, then.writes),
			};
			(delta != Traffic::default()).then(|| (name.clone(), delta))
		})
		.collect()
}

/// Every read in `sent`.
#[must_use]
pub fn reads(sent: &Sent) -> u64 {
	sent.values().map(|traffic| traffic.reads).sum()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_traffic_between_two_counts_is_their_difference() {
		let before = Sent::from([
			(
				"one".to_owned(),
				Traffic {
					reads: 4,
					writes: 0,
				},
			),
			(
				"two".to_owned(),
				Traffic {
					reads: 9,
					writes: 1,
				},
			),
		]);
		let after = Sent::from([
			(
				"one".to_owned(),
				Traffic {
					reads: 7,
					writes: 0,
				},
			),
			(
				"two".to_owned(),
				Traffic {
					reads: 9,
					writes: 1,
				},
			),
			(
				"three".to_owned(),
				Traffic {
					reads: 2,
					writes: 1,
				},
			),
		]);

		let sent = since(&before, &after);

		assert_eq!(
			sent,
			Sent::from([
				(
					"one".to_owned(),
					Traffic {
						reads: 3,
						writes: 0
					}
				),
				(
					"three".to_owned(),
					Traffic {
						reads: 2,
						writes: 1
					}
				),
			])
		);
		assert_eq!(reads(&sent), 5);
	}
}
