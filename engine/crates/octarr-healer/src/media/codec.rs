//! One name for a codec, whichever way a container spells it.

/// The common codecs of film and television files. Anything else is [`Codec::Unknown`], with the
/// file's own spelling kept in [`Track::codec_id`](super::Track::codec_id).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Codec {
	// Video
	H264,
	Hevc,
	Av1,
	Vp8,
	Vp9,
	Mpeg1Video,
	Mpeg2Video,
	/// MPEG-4 part 2, the codec of `DivX` and `Xvid`.
	Mpeg4Visual,
	Vc1,
	Theora,
	ProRes,
	// Audio
	Aac,
	Ac3,
	Eac3,
	/// Dolby `TrueHD`, and the MLP it is built on.
	TrueHd,
	/// Every DTS variant: the header alone does not tell the core from its extensions.
	Dts,
	Flac,
	Opus,
	Vorbis,
	Mp3,
	Mp2,
	Pcm,
	Alac,
	// Subtitles
	SubRip,
	/// Advanced `SubStation` Alpha and its predecessor SSA.
	Ass,
	/// Blu-ray picture subtitles.
	Pgs,
	/// DVD picture subtitles.
	VobSub,
	DvbSubtitle,
	WebVtt,
	/// 3GPP timed text (`tx3g`) and `QuickTime` text, the subtitles of MP4 files.
	TimedText,
	Ttml,
	#[default]
	Unknown,
}

impl Codec {
	/// The codec behind a Matroska codec id.
	pub(super) fn from_matroska(id: &str) -> Self {
		// Ids with a profile or a variant after the name: `A_AAC/MPEG4/LC`, `A_DTS/LOSSLESS`
		let family = |name: &str| {
			id.strip_prefix(name)
				.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
		};

		match id {
			"V_MPEG4/ISO/AVC" => Self::H264,
			"V_MPEGH/ISO/HEVC" => Self::Hevc,
			"V_AV1" => Self::Av1,
			"V_VP8" => Self::Vp8,
			"V_VP9" => Self::Vp9,
			"V_MPEG1" => Self::Mpeg1Video,
			"V_MPEG2" => Self::Mpeg2Video,
			"V_MPEG4/ISO/SP" | "V_MPEG4/ISO/ASP" | "V_MPEG4/ISO/AP" => Self::Mpeg4Visual,
			"V_THEORA" => Self::Theora,
			"V_PRORES" => Self::ProRes,
			"A_AC3" => Self::Ac3,
			"A_EAC3" => Self::Eac3,
			"A_TRUEHD" | "A_MLP" => Self::TrueHd,
			"A_FLAC" => Self::Flac,
			"A_OPUS" => Self::Opus,
			"A_VORBIS" => Self::Vorbis,
			"A_MPEG/L3" => Self::Mp3,
			"A_MPEG/L2" => Self::Mp2,
			"A_ALAC" => Self::Alac,
			"S_TEXT/UTF8" | "S_TEXT/ASCII" => Self::SubRip,
			"S_TEXT/ASS" | "S_TEXT/SSA" | "S_ASS" | "S_SSA" => Self::Ass,
			"S_HDMV/PGS" => Self::Pgs,
			"S_VOBSUB" => Self::VobSub,
			"S_DVBSUB" => Self::DvbSubtitle,
			"S_TEXT/WEBVTT" => Self::WebVtt,
			_ if family("A_AAC") => Self::Aac,
			_ if family("A_DTS") => Self::Dts,
			_ if family("A_PCM") => Self::Pcm,
			_ => Self::Unknown,
		}
	}

	/// The codec behind the type of an MP4 sample entry. `mp4a` and `mp4v` are read as the codecs
	/// they almost always hold; the box that says for certain is one this reader skips.
	pub(super) fn from_sample_entry(kind: [u8; 4]) -> Self {
		match &kind {
			b"avc1" | b"avc2" | b"avc3" | b"avc4" => Self::H264,
			b"hvc1" | b"hev1" | b"dvh1" | b"dvhe" => Self::Hevc,
			b"av01" => Self::Av1,
			b"vp08" => Self::Vp8,
			b"vp09" => Self::Vp9,
			b"mp4v" => Self::Mpeg4Visual,
			b"vc-1" => Self::Vc1,
			b"apch" | b"apcn" | b"apcs" | b"apco" | b"ap4h" | b"ap4x" => Self::ProRes,
			b"mp4a" => Self::Aac,
			b"ac-3" => Self::Ac3,
			b"ec-3" => Self::Eac3,
			b"mlpa" => Self::TrueHd,
			b"dtsc" | b"dtsh" | b"dtsl" | b"dtse" | b"dtsx" => Self::Dts,
			b"fLaC" => Self::Flac,
			b"Opus" => Self::Opus,
			b".mp3" => Self::Mp3,
			b"alac" => Self::Alac,
			b"lpcm" | b"ipcm" | b"fpcm" | b"sowt" | b"twos" => Self::Pcm,
			b"tx3g" | b"text" => Self::TimedText,
			b"wvtt" => Self::WebVtt,
			b"stpp" => Self::Ttml,
			_ => Self::Unknown,
		}
	}
}
