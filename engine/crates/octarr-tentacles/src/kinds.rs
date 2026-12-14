//! Which kind of app each tentacle is, for the head's typed access to them
//! (`octarr_core::apps::Apps`): asking for a tentacle's type is asking for its kind.
//!
//! One line per tentacle. A new tentacle adds its line here, and a test holds that the kind it
//! names is the one in the tentacle's own id.

use octarr_core::apps::{AppClient, Kind};

use crate::bazarr::Bazarr;
use crate::flaresolverr::FlareSolverr;
use crate::gluetun::Gluetun;
use crate::jellyfin::Jellyfin;
use crate::ntfy::Ntfy;
use crate::prowlarr::Prowlarr;
use crate::qbittorrent::QBittorrent;
use crate::radarr::Radarr;
use crate::seerr::Seerr;
use crate::sonarr::Sonarr;
use crate::transmission::Transmission;

macro_rules! kinds {
	($($tentacle:ty => $kind:ident,)+) => {
		$(impl AppClient for $tentacle {
			const KIND: Kind = Kind::$kind;
		})+
	};
}

kinds! {
	Bazarr => Bazarr,
	FlareSolverr => FlareSolverr,
	Gluetun => Gluetun,
	Jellyfin => Jellyfin,
	Ntfy => Ntfy,
	Prowlarr => Prowlarr,
	QBittorrent => QBittorrent,
	Radarr => Radarr,
	Seerr => Seerr,
	Sonarr => Sonarr,
	Transmission => Transmission,
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::health::Tentacle;
	use crate::http::{Connector, Credential, Secret, Settings};
	use crate::{bazarr, gluetun, jellyfin, ntfy, prowlarr, qbittorrent, radarr, seerr, sonarr};
	use crate::{flaresolverr, transmission};

	fn kind_of<T: AppClient + Tentacle>(tentacle: &T) -> (Kind, Kind) {
		(T::KIND, tentacle.id().kind)
	}

	#[test]
	fn every_tentacle_is_the_kind_its_id_says() -> Result<(), crate::http::Error> {
		let connector = Connector::new()?;
		let settings = || Settings::new("http://app.example", Credential::None);
		let key = || Secret::new("key");
		let pairs = [
			kind_of(&Bazarr::new(
				&connector,
				"a",
				Bazarr::settings("http://app.example", key())?,
				bazarr::Options::default(),
			)),
			kind_of(&FlareSolverr::new(
				&connector,
				"a",
				settings()?,
				flaresolverr::Options::default(),
			)),
			kind_of(&Gluetun::new(
				&connector,
				"a",
				settings()?,
				gluetun::Options::default(),
			)),
			kind_of(&Jellyfin::new(
				&connector,
				"a",
				settings()?,
				jellyfin::Options::default(),
			)),
			kind_of(&Ntfy::new(
				&connector,
				"a",
				settings()?,
				ntfy::Options::default(),
			)),
			kind_of(&Prowlarr::new(
				&connector,
				"a",
				settings()?,
				prowlarr::Options::default(),
			)),
			kind_of(&QBittorrent::new(
				&connector,
				"a",
				settings()?,
				qbittorrent::Options::default(),
			)),
			kind_of(&Radarr::new(
				&connector,
				"a",
				settings()?,
				radarr::Options::default(),
			)),
			kind_of(&Seerr::new(
				&connector,
				"a",
				settings()?,
				seerr::Options::default(),
			)),
			kind_of(&Sonarr::new(
				&connector,
				"a",
				settings()?,
				sonarr::Options::default(),
			)),
			kind_of(&Transmission::new(
				&connector,
				"a",
				settings()?,
				transmission::Options::default(),
			)),
		];

		for (declared, built) in pairs {
			assert_eq!(declared, built);
		}

		assert_eq!(pairs.len(), Kind::ALL.len());
		Ok(())
	}
}
