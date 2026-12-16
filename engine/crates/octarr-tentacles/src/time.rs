//! Timestamps as the apps report them.

use serde::{Deserialize, Deserializer};

/// A moment in time, in UTC.
pub use jiff::Timestamp;

/// Reads an RFC 3339 timestamp, or `None` when the field is absent, null or not a timestamp. The
/// apps write a few dates in other forms (a date without an offset, an empty string), and one such
/// field must not fail a whole response.
pub(crate) fn lenient<'de, D: Deserializer<'de>>(
	deserializer: D,
) -> Result<Option<Timestamp>, D::Error> {
	let raw = Option::<String>::deserialize(deserializer)?;

	Ok(raw.and_then(|text| text.parse().ok()))
}

/// A timestamp from Unix seconds. Apps that count in seconds write `0` or `-1` for "never", which
/// is `None` here.
#[must_use]
pub fn from_unix_seconds(seconds: i64) -> Option<Timestamp> {
	if seconds <= 0 {
		return None;
	}

	Timestamp::from_second(seconds).ok()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[derive(Deserialize)]
	struct Holder {
		#[serde(default, deserialize_with = "lenient")]
		at: Option<Timestamp>,
	}

	#[test]
	fn reads_a_timestamp_and_forgives_anything_else() -> Result<(), serde_json::Error> {
		let good: Holder = serde_json::from_str(r#"{"at":"2024-01-02T03:04:05Z"}"#)?;
		let no_offset: Holder = serde_json::from_str(r#"{"at":"2024-01-02T03:04:05"}"#)?;
		let null: Holder = serde_json::from_str(r#"{"at":null}"#)?;
		let absent: Holder = serde_json::from_str("{}")?;

		assert_eq!(good.at.map(Timestamp::as_second), Some(1_704_164_645));
		assert_eq!(no_offset.at, None);
		assert_eq!(null.at, None);
		assert_eq!(absent.at, None);
		Ok(())
	}

	#[test]
	fn treats_zero_and_negative_seconds_as_never() {
		assert_eq!(from_unix_seconds(0), None);
		assert_eq!(from_unix_seconds(-1), None);
		assert_eq!(
			from_unix_seconds(1_704_164_645).map(Timestamp::as_second),
			Some(1_704_164_645)
		);
	}
}
