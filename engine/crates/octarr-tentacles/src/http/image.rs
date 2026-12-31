//! A picture as an app serves it, and which kinds a browser is handed.

use super::{Error, Response};

/// A picture served by an app.
#[derive(Clone, PartialEq, Eq)]
pub struct Image {
	/// What it is, such as `image/jpeg`.
	pub content_type: String,
	/// The file.
	pub bytes: Vec<u8>,
}

/// Prints the type and the size, not the file.
impl std::fmt::Debug for Image {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Image")
			.field("content_type", &self.content_type)
			.field("length", &self.bytes.len())
			.finish()
	}
}

impl Image {
	/// The picture for a browser, so none that can carry a script.
	pub(crate) fn from_response(response: Response) -> Result<Self, Error> {
		let content_type = response
			.header("content-type")
			.and_then(raster_type)
			.map(str::to_owned);
		match content_type {
			Some(content_type) if !response.body.is_empty() => Ok(Self {
				content_type,
				bytes: response.body,
			}),
			_ => Err(Error::Decode(
				"the answer is not a raster picture".to_owned(),
			)),
		}
	}
}

fn raster_type(value: &str) -> Option<&str> {
	value.split(';').next().map(str::trim).filter(|kind| {
		matches!(
			*kind,
			"image/jpeg" | "image/png" | "image/webp" | "image/gif"
		)
	})
}

#[cfg(test)]
mod tests {
	use super::*;
	#[test]
	fn image_proxies_accept_only_raster_content_types() {
		for value in ["image/jpeg", "image/png", "image/webp", "image/gif"] {
			assert_eq!(raster_type(value), Some(value));
		}
		assert_eq!(raster_type("image/png; charset=binary"), Some("image/png"));
		for value in [
			"image/svg+xml",
			"image/svg+xml; charset=utf-8",
			"text/html",
			"application/octet-stream",
			"",
		] {
			assert_eq!(raster_type(value), None);
		}
	}
}
