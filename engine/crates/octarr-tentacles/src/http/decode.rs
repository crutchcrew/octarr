//! Tolerant decoding.
//!
//! The apps add fields and enum values between releases. serde already ignores a field it does not
//! know, as long as no model sets `deny_unknown_fields`. An enum value it does not know would fail
//! the whole response, so enums that come from an app are declared with [`tolerant_enum!`].

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};

use super::Error;

/// Decodes a JSON body into `T`.
pub(super) fn json<T: DeserializeOwned>(body: &[u8]) -> Result<T, Error> {
	serde_json::from_slice(body).map_err(|error| Error::Decode(error.to_string()))
}

/// Reads a field that an app may write as `null`, as the type's default. Use it with
/// `#[serde(default, deserialize_with = "or_default")]`, so a missing field reads the same way.
pub(crate) fn or_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
	D: Deserializer<'de>,
	T: Default + Deserialize<'de>,
{
	Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// Declares an enum whose values come from an app as strings.
///
/// A value that is not listed becomes `Unknown(String)` holding the app's text, never an error.
/// The same goes for a number or a null where the string should be. Do not list a variant for the
/// app's own "unknown" value: it lands in `Unknown("unknown")`.
///
/// ```ignore
/// tolerant_enum! {
///     /// Where a command stands.
///     pub enum CommandStatus {
///         /// Waiting for a worker.
///         Queued => "queued",
///         /// Finished without an error.
///         Completed => "completed",
///     }
/// }
/// ```
macro_rules! tolerant_enum {
	(
		$(#[$meta:meta])*
		$vis:vis enum $name:ident {
			$( $(#[$variant_meta:meta])* $variant:ident => $text:literal ),+ $(,)?
		}
	) => {
		$(#[$meta])*
		#[derive(Debug, Clone, PartialEq, Eq, Hash)]
		$vis enum $name {
			$( $(#[$variant_meta])* $variant, )+
			/// A value this build does not know, as the app wrote it.
			Unknown(String),
		}

		impl $name {
			/// The value as the app writes it.
			#[must_use]
			pub fn as_str(&self) -> &str {
				match self {
					$( Self::$variant => $text, )+
					Self::Unknown(raw) => raw,
				}
			}
		}

		impl Default for $name {
			fn default() -> Self {
				Self::Unknown(String::new())
			}
		}

		impl From<&str> for $name {
			fn from(raw: &str) -> Self {
				match raw {
					$( $text => Self::$variant, )+
					_ => Self::Unknown(raw.to_owned()),
				}
			}
		}

		impl ::std::fmt::Display for $name {
			fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
				f.write_str(self.as_str())
			}
		}

		impl ::serde::Serialize for $name {
			fn serialize<S: ::serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
				serializer.serialize_str(self.as_str())
			}
		}

		impl<'de> ::serde::Deserialize<'de> for $name {
			fn deserialize<D: ::serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
				struct Visitor;

				impl ::serde::de::Visitor<'_> for Visitor {
					type Value = $name;

					fn expecting(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
						f.write_str("a string")
					}

					fn visit_str<E>(self, raw: &str) -> Result<$name, E> {
						Ok($name::from(raw))
					}

					fn visit_i64<E>(self, raw: i64) -> Result<$name, E> {
						Ok($name::Unknown(raw.to_string()))
					}

					fn visit_u64<E>(self, raw: u64) -> Result<$name, E> {
						Ok($name::Unknown(raw.to_string()))
					}

					fn visit_unit<E>(self) -> Result<$name, E> {
						Ok($name::default())
					}
				}

				deserializer.deserialize_any(Visitor)
			}
		}
	};
}

pub(crate) use tolerant_enum;

#[cfg(test)]
mod tests {
	use serde::Deserialize;

	tolerant_enum! {
		/// A test enum.
		enum Colour {
			/// Red.
			Red => "red",
			/// Dark blue.
			DarkBlue => "darkBlue",
		}
	}

	#[derive(Deserialize)]
	struct Paint {
		colour: Colour,
		#[serde(default)]
		coats: u8,
		#[serde(default, deserialize_with = "super::or_default")]
		notes: Vec<String>,
	}

	#[test]
	fn reads_a_null_or_missing_field_as_the_default() -> Result<(), serde_json::Error> {
		let null: Paint = serde_json::from_str(r#"{"colour":"red","notes":null}"#)?;
		let missing: Paint = serde_json::from_str(r#"{"colour":"red"}"#)?;
		let given: Paint = serde_json::from_str(r#"{"colour":"red","notes":["dry"]}"#)?;

		assert_eq!(null.notes, Vec::<String>::new());
		assert_eq!(missing.notes, Vec::<String>::new());
		assert_eq!(given.notes, ["dry"]);
		Ok(())
	}

	#[test]
	fn keeps_a_value_it_does_not_know() -> Result<(), serde_json::Error> {
		let known: Paint = serde_json::from_str(r#"{"colour":"darkBlue","coats":2}"#)?;
		let unknown: Paint = serde_json::from_str(r#"{"colour":"ultraviolet"}"#)?;
		let number: Paint = serde_json::from_str(r#"{"colour":7}"#)?;
		let null: Paint = serde_json::from_str(r#"{"colour":null}"#)?;

		assert_eq!(known.colour, Colour::DarkBlue);
		assert_eq!(known.coats, 2);
		assert_eq!(unknown.colour, Colour::Unknown("ultraviolet".to_owned()));
		assert_eq!(number.colour, Colour::Unknown("7".to_owned()));
		assert_eq!(null.colour, Colour::Unknown(String::new()));
		Ok(())
	}

	#[test]
	fn ignores_a_field_it_does_not_know() -> Result<(), serde_json::Error> {
		let paint: Paint =
			serde_json::from_str(r#"{"colour":"red","finish":"matte","layers":[1]}"#)?;

		assert_eq!(paint.colour, Colour::Red);
		Ok(())
	}

	#[test]
	fn writes_a_value_back_as_the_app_wrote_it() -> Result<(), serde_json::Error> {
		let known = serde_json::to_string(&Colour::DarkBlue)?;
		let unknown = serde_json::to_string(&Colour::Unknown("ultraviolet".to_owned()))?;

		assert_eq!(known, r#""darkBlue""#);
		assert_eq!(unknown, r#""ultraviolet""#);
		assert_eq!(Colour::Red.to_string(), "red");
		Ok(())
	}
}
