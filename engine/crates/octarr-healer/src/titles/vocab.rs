//! The words release names are made of.
//!
//! A key is one to three folded words run together, so "WEB-DL", "WEB.DL" and "WEBDL" are all
//! `webdl`. Tags are either anchors, which end a scene-style title wherever they stand, or weak:
//! weak tags are only read as tags once the title is over, because they are also ordinary words.

use super::model::{AudioCodec, Language, Marker, Resolution, Revision, Source, VideoCodec};

/// No key is longer than this, so no longer word needs a lookup.
pub(super) const MAX_KEY_BYTES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tag {
	Resolution(Resolution),
	Source(Source),
	/// A source that also says the stream was not encoded again.
	SourceRemux(Source),
	Codec(VideoCodec),
	AudioCodec(AudioCodec),
	Language(Language),
	Multi,
	/// The "DL" of some scenes: two languages. Only read after a language or a dub marker.
	DualLanguage,
	Dubbed,
	VoiceOver,
	Original,
	Subs,
	/// Original audio with subtitles in one language, in one word.
	OriginalWithSubs(Language),
	Revision(Revision),
	Upscale,
	Marker(Marker),
	CompleteSeries,
}

pub(super) struct Entry {
	pub tag: Tag,
	/// Whether the tag ends a scene-style title.
	pub anchor: bool,
	/// Whether the tag may stand between a title and its first anchor without being part of
	/// the title: language markers and "complete".
	pub peelable: bool,
}

const fn anchor(tag: Tag) -> Entry {
	Entry {
		tag,
		anchor: true,
		peelable: false,
	}
}

const fn weak(tag: Tag) -> Entry {
	Entry {
		tag,
		anchor: false,
		peelable: false,
	}
}

const fn peelable(tag: Tag) -> Entry {
	Entry {
		tag,
		anchor: false,
		peelable: true,
	}
}

pub(super) fn lookup(key: &str) -> Option<Entry> {
	use Tag::{AudioCodec as Audio, Codec, Resolution as Res, Source as Src};
	Some(match key {
		"480p" | "480i" => anchor(Res(Resolution::Sd480)),
		"576p" | "576i" => anchor(Res(Resolution::Sd576)),
		"720p" | "720i" | "1280x720" => anchor(Res(Resolution::Hd720)),
		"1080p" | "1080i" | "1920x1080" => anchor(Res(Resolution::Hd1080)),
		"2160p" | "4k" | "uhd" | "3840x2160" => anchor(Res(Resolution::Uhd2160)),
		"4320p" | "8k" => anchor(Res(Resolution::Uhd4320)),

		// "Complete" before a disc source is the whole disc, not the whole show.
		"bluray" | "bdrip" | "brrip" | "bdmv" | "completebluray" | "completeuhdbluray" => {
			anchor(Src(Source::BluRay))
		}
		"bdremux" => anchor(Tag::SourceRemux(Source::BluRay)),
		"webdl" => anchor(Src(Source::WebDl)),
		"webrip" | "webdlrip" | "hdrip" => anchor(Src(Source::WebRip)),
		"hdtv" | "hdtvrip" => anchor(Src(Source::Hdtv)),
		"pdtv" | "sdtv" | "dsr" | "tvrip" | "satrip" => anchor(Src(Source::Sdtv)),
		"dvdrip" | "dvdr" | "dvd5" | "dvd9" => anchor(Src(Source::Dvd)),
		"vhsrip" => anchor(Src(Source::Vhs)),
		"camrip" | "hdcam" | "telesync" | "telecine" => anchor(Src(Source::Cam)),
		"dvdscr" | "screener" => anchor(Src(Source::Screener)),
		"web" => weak(Src(Source::WebDl)),
		"bd" => weak(Src(Source::BluRay)),
		"dvd" => weak(Src(Source::Dvd)),
		"vhs" => weak(Src(Source::Vhs)),
		"cam" | "ts" | "tc" => weak(Src(Source::Cam)),
		"remux" => weak(Tag::Marker(Marker::Remux)),

		"x264" | "h264" | "avc" => anchor(Codec(VideoCodec::H264)),
		"x265" | "h265" | "hevc" => anchor(Codec(VideoCodec::H265)),
		"av1" => anchor(Codec(VideoCodec::Av1)),
		"vp9" => anchor(Codec(VideoCodec::Vp9)),
		"xvid" => anchor(Codec(VideoCodec::Xvid)),
		"divx" => anchor(Codec(VideoCodec::DivX)),
		"mpeg2" => anchor(Codec(VideoCodec::Mpeg2)),
		"vc1" => anchor(Codec(VideoCodec::Vc1)),

		"aac" => weak(Audio(AudioCodec::Aac)),
		"ac3" | "dd" => weak(Audio(AudioCodec::Ac3)),
		"eac3" | "ddp" | "ddplus" => weak(Audio(AudioCodec::Eac3)),
		"dts" => weak(Audio(AudioCodec::Dts)),
		"dtshd" | "dtshdma" | "dtsma" => weak(Audio(AudioCodec::DtsHd)),
		"truehd" => weak(Audio(AudioCodec::TrueHd)),
		"flac" => weak(Audio(AudioCodec::Flac)),
		"opus" => weak(Audio(AudioCodec::Opus)),
		"mp3" => weak(Audio(AudioCodec::Mp3)),
		"pcm" | "lpcm" => weak(Audio(AudioCodec::Pcm)),

		"multi" => peelable(Tag::Multi),
		"dl" => peelable(Tag::DualLanguage),
		"dubbed" | "дубляж" | "дублированный" => peelable(Tag::Dubbed),
		"dual" | "dualaudio" => peelable(Tag::Marker(Marker::DualAudio)),
		"dub" => weak(Tag::Dubbed),
		"mvo" | "dvo" | "avo" | "voiceover" => weak(Tag::VoiceOver),
		"original" | "orig" | "оригинал" => weak(Tag::Original),
		"sub" | "subs" | "subbed" | "subtitles" | "multisub" | "multisubs" | "esub" | "esubs"
		| "суб" | "субтитры" => weak(Tag::Subs),
		"vostfr" => weak(Tag::OriginalWithSubs(Language::French)),

		"proper" => weak(Tag::Revision(Revision::Proper)),
		"repack" | "rerip" => weak(Tag::Revision(Revision::Repack)),
		"upscale" | "upscaled" | "upscaling" | "upconvert" | "aiupscale" | "aiupscaled"
		| "aiupscaling" | "aienhanced" => weak(Tag::Upscale),

		"hdr" | "hdr10" | "hdr10plus" => weak(Tag::Marker(Marker::Hdr)),
		"dv" | "dovi" | "dolbyvision" => weak(Tag::Marker(Marker::DolbyVision)),
		"10bit" | "hi10p" => weak(Tag::Marker(Marker::TenBit)),
		"extended" | "uncut" | "unrated" | "remastered" | "imax" | "directorscut" => {
			weak(Tag::Marker(Marker::Edition))
		}
		"internal" => weak(Tag::Marker(Marker::Internal)),
		"complete" => peelable(Tag::Marker(Marker::Complete)),
		"completeseries" | "fullseries" => anchor(Tag::CompleteSeries),

		_ => return language(key),
	})
}

fn language(key: &str) -> Option<Entry> {
	let (language, full_name) = match key {
		"chinese" | "mandarin" | "cantonese" => (Language::Chinese, true),
		"chi" | "zho" => (Language::Chinese, false),
		"czech" => (Language::Czech, true),
		"cze" | "ces" => (Language::Czech, false),
		"danish" => (Language::Danish, true),
		"dan" => (Language::Danish, false),
		"dutch" => (Language::Dutch, true),
		"nld" => (Language::Dutch, false),
		"english" => (Language::English, true),
		"eng" | "англ" | "английский" => (Language::English, false),
		"finnish" => (Language::Finnish, true),
		"fin" => (Language::Finnish, false),
		"french" | "truefrench" => (Language::French, true),
		"fre" | "fra" => (Language::French, false),
		"german" => (Language::German, true),
		"ger" | "deu" => (Language::German, false),
		"hindi" => (Language::Hindi, true),
		"hin" => (Language::Hindi, false),
		"hungarian" => (Language::Hungarian, true),
		"hun" => (Language::Hungarian, false),
		"italian" => (Language::Italian, true),
		"ita" => (Language::Italian, false),
		"japanese" => (Language::Japanese, true),
		"jpn" | "jap" => (Language::Japanese, false),
		"korean" => (Language::Korean, true),
		"kor" => (Language::Korean, false),
		"norwegian" => (Language::Norwegian, true),
		"nor" => (Language::Norwegian, false),
		"polish" => (Language::Polish, true),
		"pol" => (Language::Polish, false),
		"portuguese" => (Language::Portuguese, true),
		"por" => (Language::Portuguese, false),
		"russian" => (Language::Russian, true),
		"rus" | "рус" | "русский" => (Language::Russian, false),
		"spanish" | "castellano" | "latino" => (Language::Spanish, true),
		"spa" | "esp" => (Language::Spanish, false),
		"swedish" => (Language::Swedish, true),
		"swe" => (Language::Swedish, false),
		"turkish" => (Language::Turkish, true),
		"tur" => (Language::Turkish, false),
		"ukrainian" => (Language::Ukrainian, true),
		"ukr" | "укр" | "украинский" => (Language::Ukrainian, false),
		_ => return None,
	};
	// Only a full name is safe to take off the end of a title: the short codes are words too.
	Some(Entry {
		tag: Tag::Language(language),
		anchor: false,
		peelable: full_name,
	})
}

/// The file extensions the parser sets aside when one ends a name.
pub(super) fn is_extension(word: &str) -> bool {
	matches!(
		word,
		"mkv"
			| "mp4"
			| "m4v"
			| "avi"
			| "mov"
			| "wmv"
			| "mpg"
			| "mpeg"
			| "webm"
			| "ts"
			| "m2ts"
			| "srt"
			| "ass"
			| "sub"
			| "idx"
			| "nfo"
	)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn joined_spellings_share_a_key() {
		let source = lookup("webdl").map(|entry| (entry.tag, entry.anchor));
		let codec = lookup("h265").map(|entry| (entry.tag, entry.anchor));

		assert_eq!(source, Some((Tag::Source(Source::WebDl), true)));
		assert_eq!(codec, Some((Tag::Codec(VideoCodec::H265), true)));
	}

	#[test]
	fn only_full_language_names_are_peelable() {
		let full = lookup("german").map(|entry| entry.peelable);
		let code = lookup("ger").map(|entry| entry.peelable);

		assert_eq!(full, Some(true));
		assert_eq!(code, Some(false));
	}

	#[test]
	fn every_key_fits_the_lookup_bound() {
		let longest = [
			"дублированный",
			"completeseries",
			"directorscut",
			"украинский",
		]
		.iter()
		.map(|key| key.len())
		.max();

		assert!(longest.is_some_and(|bytes| bytes <= MAX_KEY_BYTES));
	}
}
