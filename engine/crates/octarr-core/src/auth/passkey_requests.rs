//! What the passkey endpoints ask of [`Auth`]: the ceremonies of [`webauthn`](super::webauthn)
//! with the limiter, the log and the session around them.

use super::challenges::{self, Binding, Purpose};
use super::passkeys::{self, Addition, MAX_PASSKEYS, NewPasskey, Passkey, Use, passkey_name};
use super::sessions::{self, Session};
use super::webauthn::{
	self, AuthenticationBody, Ceremony, NO_CHALLENGE, RegistrationBody, RelyingParty,
};
use super::{Auth, AuthError, Client, Failure, Opened, Outcome, too_many_attempts, users};
use crate::log;

/// Stands where the username does in the count of password attempts.
const ANY_PASSKEY: &str = "";

/// As much of a refusal's reason as goes to the log.
const REASON_MAX: usize = 200;

fn too_many_passkeys() -> Failure {
	Failure::new(
		409,
		format!("You already have {MAX_PASSKEYS} passkeys. Remove one to add another."),
	)
}

/// The log line for a passkey that was turned down. The reason is quoted and cut short, so text an
/// authenticator's answer carried can't start a log line of its own or fill the log.
fn refusal_line(what: &str, reason: &str) -> String {
	let short: String = reason.chars().take(REASON_MAX).collect();
	let quoted = serde_json::to_string(&short).unwrap_or_else(|_| "\"\"".to_owned());

	format!("{what}: {quoted}")
}

/// Why a passkey was turned down goes to the log and not to the browser. It is usually an address
/// that doesn't match the one octarr sees, which nobody could work out from the message on the
/// page.
fn log_refusal(what: &str, reason: &str) {
	log::tagged("passkeys", format_args!("{}", refusal_line(what, reason)));
}

/// What became of an authenticator's answer to a challenge for adding a passkey.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Registered {
	Added,
	/// The one refusal the user is told the reason for: they have as many passkeys as allowed.
	Full,
	/// Refused, with the reason for the log.
	Refused(String),
}

/// A sign-in with a passkey that was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasskeyRefusal {
	pub failure: Failure,
	/// Whether the answer was looked at, which spent its challenge: the cookie goes then.
	pub challenge_spent: bool,
}

impl Auth {
	/// The user's passkeys, oldest first.
	pub async fn passkeys(&self, session: &Session) -> Result<Vec<Passkey>, AuthError> {
		let user_id = session.user.id;

		self.db()
			.read(move |connection| {
				Ok(passkeys::list(connection, user_id)?
					.into_iter()
					.map(|stored| stored.passkey)
					.collect())
			})
			.await
	}

	/// What the browser needs to make a passkey for the signed-in user. Refused when they already
	/// have as many as allowed.
	pub async fn passkey_registration_options(
		&self,
		rp: &RelyingParty,
		session: &Session,
	) -> Result<Outcome<Ceremony>, AuthError> {
		let challenge_id = challenges::new_id()?;
		let now = self.now();
		let (rp, session) = (rp.clone(), session.clone());

		let ceremony = self
			.db()
			.write(move |tx| {
				let options = webauthn::begin_registration(tx, &rp, &session, &challenge_id, now)?;

				Ok::<_, AuthError>(options.map(|options| Ceremony {
					challenge_id,
					options,
				}))
			})
			.await?;

		Ok(ceremony.ok_or_else(too_many_passkeys))
	}

	/// Checks the authenticator's answer and stores the passkey it made for the session's user.
	pub(crate) async fn finish_registration(
		&self,
		rp: &RelyingParty,
		session: &Session,
		challenge_id: Option<&str>,
		body: &RegistrationBody,
	) -> Result<Registered, AuthError> {
		let Some(challenge_id) = challenge_id.map(str::to_owned) else {
			return Ok(Registered::Refused(NO_CHALLENGE.to_owned()));
		};

		let now = self.now();
		let session_id = session.id.clone();
		// Taken in a transaction of its own: the challenge is spent whatever the answer turns out
		// to be
		let state = self
			.db()
			.write(move |tx| {
				let binding = Binding {
					purpose: Purpose::Registration,
					session_id: Some(&session_id),
				};

				Ok::<_, AuthError>(challenges::take(tx, &challenge_id, binding, now)?)
			})
			.await?;

		let Some(state) = state else {
			return Ok(Registered::Refused(NO_CHALLENGE.to_owned()));
		};

		let checked = {
			let (rp, sent) = (rp.clone(), body.response.clone());

			tokio::task::spawn_blocking(move || webauthn::check_registration(&rp, &state, &sent))
				.await
				.map_err(|error| AuthError::Task(error.to_string()))?
		};

		let credential = match checked {
			Ok(credential) => credential,
			Err(reason) => return Ok(Registered::Refused(reason)),
		};

		let name = passkey_name(&body.name);
		let session = session.clone();
		let now = self.now();
		let added = self
			.db()
			.write(move |tx| {
				Ok::<_, AuthError>(passkeys::add(
					tx,
					&NewPasskey {
						id: &credential.id,
						user_id: session.user.id,
						credential: &credential.credential,
						counter: credential.counter,
						transports: &credential.transports,
						backup_eligible: credential.backup_eligible,
						backed_up: credential.backed_up,
						name: &name,
						session_id: Some(&session.id),
					},
					now,
				)?)
			})
			.await?;

		Ok(match added {
			Addition::Stored => Registered::Added,
			Addition::Full => Registered::Full,
			Addition::Taken => {
				Registered::Refused("the credential is already registered".to_owned())
			}
			Addition::SignedOut => {
				Registered::Refused("the session ended before the passkey was stored".to_owned())
			}
		})
	}

	/// Adds the passkey the browser made to the signed-in user.
	pub async fn register_passkey(
		&self,
		rp: &RelyingParty,
		session: &Session,
		challenge_id: Option<&str>,
		body: &RegistrationBody,
	) -> Result<Outcome, AuthError> {
		Ok(
			match self
				.finish_registration(rp, session, challenge_id, body)
				.await?
			{
				Registered::Added => Ok(()),
				Registered::Full => Err(too_many_passkeys()),
				Registered::Refused(reason) => {
					log_refusal(
						&format!("No passkey added for {}", session.user.username),
						&reason,
					);

					Err(Failure::new(
						400,
						"That passkey couldn't be added. Try again.",
					))
				}
			},
		)
	}

	/// Removes one of the user's passkeys. Their sessions stay, the ones it opened included.
	pub async fn forget_passkey(&self, session: &Session, id: &str) -> Result<bool, AuthError> {
		let (user_id, id) = (session.user.id, id.to_owned());

		self.db()
			.write(move |tx| Ok(passkeys::remove(tx, user_id, &id)?))
			.await
	}

	/// What the browser needs to ask for a passkey. Open to anyone: it says nothing about any
	/// account.
	pub async fn passkey_sign_in_options(&self, rp: &RelyingParty) -> Result<Ceremony, AuthError> {
		let challenge_id = challenges::new_id()?;
		let now = self.now();
		let rp = rp.clone();

		self.db()
			.write(move |tx| {
				let options = webauthn::begin_authentication(tx, &rp, &challenge_id, now)?;

				Ok(Ceremony {
					challenge_id,
					options,
				})
			})
			.await
	}

	/// Checks a passkey's answer to a sign-in challenge and, when it holds, opens a session. `Err`
	/// is the reason for the log.
	pub(crate) async fn finish_authentication(
		&self,
		rp: &RelyingParty,
		client: &Client,
		challenge_id: Option<&str>,
		body: &AuthenticationBody,
	) -> Result<Result<Opened, String>, AuthError> {
		let Some(challenge_id) = challenge_id.map(str::to_owned) else {
			return Ok(Err(NO_CHALLENGE.to_owned()));
		};

		let now = self.now();
		let passkey_id = body.passkey_id().to_owned();
		// The challenge is spent here, whatever the answer turns out to be
		let found = self
			.db()
			.write(move |tx| {
				let binding = Binding {
					purpose: Purpose::Authentication,
					session_id: None,
				};

				Ok::<_, AuthError>(match challenges::take(tx, &challenge_id, binding, now)? {
					Some(state) => Some((state, passkeys::find(tx, &passkey_id)?)),
					None => None,
				})
			})
			.await?;

		let Some((state, stored)) = found else {
			return Ok(Err(NO_CHALLENGE.to_owned()));
		};

		let Some(stored) = stored else {
			return Ok(Err("no such passkey".to_owned()));
		};

		let (checked, stored) = {
			let (rp, sent) = (rp.clone(), body.response.clone());

			tokio::task::spawn_blocking(move || {
				(
					webauthn::check_authentication(&rp, &state, &stored, &sent),
					stored,
				)
			})
			.await
			.map_err(|error| AuthError::Task(error.to_string()))?
		};

		let verified = match checked {
			Ok(verified) => verified,
			Err(reason) => return Ok(Err(reason)),
		};

		let token = sessions::new_token()?;
		let user_agent = client.user_agent.clone();
		let now = self.now();

		// The passkey may have been removed or used again while its answer was being checked. The
		// session only opens if the counter the answer was checked against is still the stored one.
		let opened = self
			.db()
			.write(move |tx| {
				let recorded = passkeys::record_use(
					tx,
					&stored.passkey.id,
					&Use {
						user_id: stored.user_id,
						from: stored.counter,
						to: verified.counter,
						backed_up: verified.backed_up,
						credential: &verified.credential,
					},
					now,
				)?;

				let user = if recorded {
					users::find(tx, stored.user_id)?
				} else {
					None
				};

				let Some(user) = user else {
					return Ok::<_, AuthError>(None);
				};

				let id = sessions::create(tx, &token, user.id, user_agent.as_deref(), now)?;

				Ok(Some(Opened {
					token,
					session: Session { user, id },
				}))
			})
			.await?;

		if opened.is_some() {
			self.sessions_changed();
		}

		Ok(opened.ok_or_else(|| "the passkey was removed or used meanwhile".to_owned()))
	}

	/// Checks a passkey's answer and, when it holds, opens a session.
	pub async fn sign_in_with_passkey(
		&self,
		rp: &RelyingParty,
		client: &Client,
		challenge_id: Option<&str>,
		body: &AuthenticationBody,
	) -> Result<Result<Opened, PasskeyRefusal>, AuthError> {
		let attempts = &self.inner.passkey_attempts;

		// Counted before the signature check, so attempts sent together can't all slip past the limit
		if let Err(wait) = attempts.attempt(ANY_PASSKEY, &client.address, self.now()) {
			return Ok(Err(PasskeyRefusal {
				failure: too_many_attempts(wait),
				challenge_spent: false,
			}));
		}

		match self
			.finish_authentication(rp, client, challenge_id, body)
			.await?
		{
			Ok(opened) => {
				attempts.succeeded(ANY_PASSKEY, &client.address);

				Ok(Ok(opened))
			}
			Err(reason) => {
				log_refusal("Passkey sign-in refused", &reason);

				Ok(Err(PasskeyRefusal {
					// One message for every case, so the answer doesn't say whether a passkey is known
					// here
					failure: Failure::new(401, "That passkey can't sign you in."),
					challenge_spent: true,
				}))
			}
		}
	}
}

#[cfg(test)]
mod tests;
