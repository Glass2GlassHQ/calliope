//! Declarative scenario spec, loaded from TOML. Three modes:
//! - differential: decode the input and compare per-frame hashes against a
//!   reference engine (`[video]` geometry, or probed via ffprobe).
//! - robustness: corrupt the input via `[fault]` and assert every engine
//!   degrades gracefully instead of crashing or hanging.
//! - soak: repeat the run via `[soak]` and assert it never crashes or hangs.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::fault::Fault;
use crate::produce::Produce;
use crate::{Error, Result};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Scenario {
    pub id: String,
    /// engines to run; unknown ids fail loudly at run time
    pub engines: Vec<String>,
    /// engine whose frame hashes are the oracle; must be in `engines`
    pub reference: String,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub input: Input,
    /// decoded geometry for a differential scenario; omit to probe it (ffprobe)
    pub video: Option<Video>,
    /// decoded audio target for an audio scenario. Mutually exclusive with
    /// `[video]`: a scenario decodes video or audio, not both. Audio is
    /// whole-stream hashed (frame boundaries differ across decoders), so it
    /// wires into the differential / determinism modes, not the video-geometry
    /// ones (encode / roundtrip / resolution-change).
    pub audio: Option<Audio>,
    /// present for a robustness scenario: corrupt the input before running
    pub fault: Option<Fault>,
    /// corrupt-input differential: with `[fault]`, also cross-compare each
    /// engine's decode *outcome* (decoded vs rejected) against the reference,
    /// not just crash / hang. A pixel compare is meaningless on corrupt input
    /// (error concealment is implementation-defined), so the signal is
    /// structural: the high-value split is an engine decoding a stream the
    /// reference refused (the too-lenient-parser class). Divergences are
    /// advisory; only a crash / hang fails the run.
    #[serde(default)]
    pub outcome_diff: bool,
    /// present for a soak scenario: repeat the run and watch for instability
    pub soak: Option<Soak>,
    /// present for a determinism scenario: run each engine repeatedly (and,
    /// where the engine has one, a threaded variant) and assert every run's
    /// output is byte-identical. No reference engine; a self-comparison, so it
    /// isolates nondeterminism / threading bugs without reference-quirk noise.
    pub determinism: Option<Determinism>,
    /// golden scenario: assert each engine's whole decoded output matches the
    /// corpus vector's `decoded-md5` (the official conformance hash). No
    /// reference engine; requires a `corpus` input carrying that hash + format.
    #[serde(default)]
    pub golden: bool,
    /// encode round-trip scenario: the engine transcodes the input (decode ->
    /// re-encode with a named encoder); ffmpeg then decodes that bitstream and
    /// PSNR-compares it to the reference decode of the original. Fails if the
    /// encoder crashes, produces an undecodable stream, or drops below `psnr-min`.
    pub roundtrip: Option<Roundtrip>,
    /// encode-differential scenario: ffmpeg encodes a synthetic lavfi source,
    /// then the engines differential-decode the result (bit-exact). Exercises
    /// decoders on bitstreams the conformance corpus never produced. See
    /// [`Encode`]. Judged as a plain differential run.
    pub encode: Option<Encode>,
    /// resolution-change scenario: decode a stream whose frame geometry changes
    /// mid-playback and require each engine to survive (no crash / hang) and emit
    /// the expected total decoded bytes (the per-frame size sequence from
    /// ffprobe). Targets the engine's own caps / buffer renegotiation, not the
    /// codec core. No pixel oracle: ffmpeg's CLI normalizes output geometry on a
    /// resolution change, so it can't reference the pixels bit-exactly.
    #[serde(default)]
    pub resolution_change: bool,
    /// deinterlace differential: insert each engine's single-rate yadif
    /// (top-field-first, forced on every frame) between decode and the raw
    /// dump. All three engines implement the same yadif kernel, so the frames
    /// stay bit-exact and the normal per-frame compare judges them. Only valid
    /// on a frame-judging video scenario.
    #[serde(default)]
    pub deinterlace: bool,
    /// overlay pass-through: insert the engine's no-cue text overlay bracketed
    /// by colorspace converts between decode and the raw dump. The overlay
    /// paints nothing, but the RGBA round-trip plus a strict RGBA-only element
    /// exercise mid-stream caps renegotiation over a real demux / decode (the
    /// g2g M959 class), which decode-to-dump pipelines never hit. Round-trip
    /// chroma math differs per engine, so frames are NOT bit-exact across
    /// engines: only valid on a [determinism] scenario.
    #[serde(default)]
    pub overlay: bool,
    // each engine encodes and muxes the input, external validators judge the output
    pub produce: Option<Produce>,
    // only the sweep sets the fields below, a scenario file cannot
    // bytes per filesrc read, None keeps the engine default
    #[serde(skip)]
    pub blocksize: Option<u32>,
    // decode into checksumsink, so each frame's pts and digest land on stdout
    #[serde(skip)]
    pub timestamps: bool,
    // decode the stream of this index among the streams of its kind, counted as ffprobe counts
    #[serde(skip)]
    pub stream_index: Option<usize>,
    #[serde(skip)]
    pub seek: Option<Seek>,
    // copy the file's streams into another container instead of decoding them
    #[serde(skip)]
    pub remux: Option<Remux>,
}

// decode from one seek, comparing what the reference decodes in `length`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seek {
    // seconds from the start of the file, the text both engines receive
    pub target: String,
    pub length: SeekLength,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeekLength {
    Frames(usize),
    Seconds(u32),
}

// which of the file's first video and audio streams go into the container, both through the fan-in muxer
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Remux {
    pub container: RemuxContainer,
    pub video: bool,
    pub audio: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemuxContainer {
    Mp4,
    Matroska,
    MpegTs,
    Flv,
}

impl RemuxContainer {
    pub const ALL: [Self; 4] = [Self::Mp4, Self::Matroska, Self::MpegTs, Self::Flv];

    // the gst-launch muxer element
    pub fn muxer(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4mux",
            Self::Matroska => "matroskamux",
            Self::MpegTs => "mpegtsmux",
            Self::Flv => "flvmux",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Matroska => "mkv",
            Self::MpegTs => "ts",
            Self::Flv => "flv",
        }
    }
}

/// Encode-differential config: ffmpeg encodes a lavfi source into an elementary
/// stream that then feeds the normal differential decode compare. ffmpeg goes
/// forward (encode), the other engines go reverse (decode), and the per-frame
/// compare is bit-exact. The `args` select profiles / features the Fluster
/// vectors lack, so a decode divergence here is a real decoder bug against a
/// hard oracle (unlike the PSNR round-trip, which only smoke-tests an encoder).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Encode {
    /// ffmpeg lavfi source spec (e.g. `testsrc2=size=352x288:rate=30:duration=2`);
    /// its size must match `[video]`.
    pub source: String,
    /// ffmpeg encoder that generates the stream (e.g. `libx264`).
    pub encoder: String,
    /// extra ffmpeg args selecting profile / features (e.g. `-profile:v high`).
    #[serde(default)]
    pub args: Vec<String>,
    /// the elementary stream's extension so ffmpeg / decodebin type it (e.g. `h264`).
    #[serde(default = "default_roundtrip_ext")]
    pub output_ext: String,
}

/// Encode round-trip config: transcode the input through `encoder`, then require
/// ffmpeg to decode the result at >= `psnr_min` dB versus the reference decode.
/// Exercises the encoders (undecodable output / crashes / gross corruption),
/// which the decode-only modes never touch.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Roundtrip {
    /// The engine's encoder element (e.g. `x264enc`), plugged after `decodebin`.
    pub encoder: String,
    /// Minimum acceptable PSNR (dB) of the round-tripped decode vs the reference.
    #[serde(default = "default_psnr_min")]
    pub psnr_min: f64,
    /// The encoded elementary stream's extension so ffmpeg types it (e.g. `h264`).
    #[serde(default = "default_roundtrip_ext")]
    pub output_ext: String,
}

fn default_psnr_min() -> f64 {
    30.0
}

fn default_roundtrip_ext() -> String {
    "h264".into()
}

/// Repeat the run `iterations` times and assert it never crashes or hangs on
/// any iteration. Catches intermittent / order-dependent failures a single
/// pass misses. Each iteration is a fresh process, so this is a stability
/// probe, not a within-process memory-leak endurance test.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Soak {
    pub iterations: usize,
}

/// Repeat each engine `runs` times and require byte-identical output every
/// time. With `threads`, also run the engine's threaded variant (if it has
/// one) and require it to match too, catching threading-order bugs.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Determinism {
    #[serde(default = "default_determinism_runs")]
    pub runs: usize,
    #[serde(default = "default_true")]
    pub threads: bool,
}

fn default_determinism_runs() -> usize {
    3
}

fn default_true() -> bool {
    true
}

impl Scenario {
    /// robustness scenarios assert graceful degradation, not frame equality
    pub fn is_robustness(&self) -> bool {
        self.fault.is_some()
    }

    /// corrupt-input differential: a robustness scenario that also cross-compares
    /// decode outcomes across engines
    pub fn is_outcome_diff(&self) -> bool {
        self.outcome_diff
    }

    pub fn is_soak(&self) -> bool {
        self.soak.is_some()
    }

    pub fn is_golden(&self) -> bool {
        self.golden
    }

    /// an audio scenario decodes to PCM and hashes the whole stream
    pub fn is_audio(&self) -> bool {
        self.audio.is_some()
    }

    pub fn is_determinism(&self) -> bool {
        self.determinism.is_some()
    }

    pub fn is_roundtrip(&self) -> bool {
        self.roundtrip.is_some()
    }

    pub fn is_encode(&self) -> bool {
        self.encode.is_some()
    }

    pub fn is_resolution_change(&self) -> bool {
        self.resolution_change
    }

    pub fn is_produce(&self) -> bool {
        self.produce.is_some()
    }

    /// A plain differential scenario hashes and compares decoded frames per-frame
    /// against a reference engine. An encode scenario is also differential: it
    /// just generates its input with ffmpeg first, so it judges frames too.
    pub fn judges_frames(&self) -> bool {
        self.fault.is_none()
            && self.soak.is_none()
            && !self.golden
            && self.determinism.is_none()
            && self.roundtrip.is_none()
            && !self.resolution_change
            && self.produce.is_none()
            && self.remux.is_none()
    }
}

fn default_timeout() -> u64 {
    120
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Input {
    /// corpus vector id, resolved and fetched through the manifest
    pub corpus: Option<String>,
    /// local file, relative paths resolve against the scenario file's dir
    pub path: Option<PathBuf>,
}

/// Decoded geometry. Given in the scenario, or filled by [`crate::probe`]
/// (ffprobe) when a differential scenario omits `[video]`. Raw-dump engines
/// are hashed by chunking their output into frames of this size, so it must
/// match the format ffmpeg decodes natively (the engines convert to it as an
/// identity, not a lossy re-sample).
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Video {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
}

/// Decoded pixel layouts we can chunk into frames and cross-check bit-exactly.
/// The planar YUV family (I420/I422/I444 at 8/10/12-bit) plus semi-planar NV12
/// are all identity conversions from a decoder's native output, so a raw dump
/// stays byte-identical to ffmpeg's. Packed RGB / YUYV are matrix- or
/// order-dependent (not bit-exact across engines) and stay unsupported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PixelFormat {
    I420,
    I422,
    I444,
    Nv12,
    #[serde(rename = "i420p10")]
    I420p10,
    #[serde(rename = "i420p12")]
    I420p12,
    #[serde(rename = "i422p10")]
    I422p10,
    #[serde(rename = "i422p12")]
    I422p12,
    #[serde(rename = "i444p10")]
    I444p10,
    #[serde(rename = "i444p12")]
    I444p12,
}

impl PixelFormat {
    /// map an ffprobe `pix_fmt` string to a supported format
    pub fn from_pix_fmt(pix_fmt: &str) -> Option<Self> {
        match pix_fmt {
            "yuv420p" => Some(Self::I420),
            "yuv422p" => Some(Self::I422),
            "yuv444p" => Some(Self::I444),
            "nv12" => Some(Self::Nv12),
            "yuv420p10le" => Some(Self::I420p10),
            "yuv420p12le" => Some(Self::I420p12),
            "yuv422p10le" => Some(Self::I422p10),
            "yuv422p12le" => Some(Self::I422p12),
            "yuv444p10le" => Some(Self::I444p10),
            "yuv444p12le" => Some(Self::I444p12),
            _ => None,
        }
    }

    /// the format name GStreamer's `video/x-raw,format=` uses
    pub fn gst_format(self) -> &'static str {
        match self {
            Self::I420 => "I420",
            Self::I422 => "Y42B",
            Self::I444 => "Y444",
            Self::Nv12 => "NV12",
            Self::I420p10 => "I420_10LE",
            Self::I420p12 => "I420_12LE",
            Self::I422p10 => "I422_10LE",
            Self::I422p12 => "I422_12LE",
            Self::I444p10 => "Y444_10LE",
            Self::I444p12 => "Y444_12LE",
        }
    }

    /// the ffmpeg `pix_fmt` / `format=` filter name
    pub fn ffmpeg_pix_fmt(self) -> &'static str {
        match self {
            Self::I420 => "yuv420p",
            Self::I422 => "yuv422p",
            Self::I444 => "yuv444p",
            Self::Nv12 => "nv12",
            Self::I420p10 => "yuv420p10le",
            Self::I420p12 => "yuv420p12le",
            Self::I422p10 => "yuv422p10le",
            Self::I422p12 => "yuv422p12le",
            Self::I444p10 => "yuv444p10le",
            Self::I444p12 => "yuv444p12le",
        }
    }

    /// bytes per sample: 2 for the 10-/12-bit formats (each sample a LE u16), else 1
    fn bytes_per_sample(self) -> usize {
        match self {
            Self::I420p10
            | Self::I420p12
            | Self::I422p10
            | Self::I422p12
            | Self::I444p10
            | Self::I444p12 => 2,
            _ => 1,
        }
    }

    /// true for the fully-planar I420/I422/I444 family (three separate Y/U/V
    /// planes), which the decoders emit directly; false for semi-planar NV12,
    /// which a planar decode reaches only through a videoconvert.
    pub fn is_planar_yuv(self) -> bool {
        !matches!(self, Self::Nv12)
    }

    /// chroma right-shift from luma dims as (horizontal, vertical): 4:2:0 =
    /// (1, 1), 4:2:2 = (1, 0), 4:4:4 = (0, 0). NV12 is 4:2:0 subsampled (its
    /// two chroma samples are interleaved, but the sample count matches I420).
    fn chroma_shift(self) -> (u32, u32) {
        match self {
            Self::I420 | Self::I420p10 | Self::I420p12 | Self::Nv12 => (1, 1),
            Self::I422 | Self::I422p10 | Self::I422p12 => (1, 0),
            Self::I444 | Self::I444p10 | Self::I444p12 => (0, 0),
        }
    }
}

impl Video {
    /// bytes per frame, matching ffmpeg's tightly packed framemd5 layout
    pub fn frame_size(&self) -> usize {
        let (w, h) = (self.width as usize, self.height as usize);
        let (sx, sy) = self.format.chroma_shift();
        let luma = w * h;
        // two chroma planes (U, V), each subsampled per the format; NV12
        // interleaves them but carries the same sample count
        let chroma = w.div_ceil(1 << sx) * h.div_ceil(1 << sy);
        (luma + 2 * chroma) * self.format.bytes_per_sample()
    }
}

/// PCM sample format for the normalized audio comparison. S16LE (interleaved
/// 16-bit little-endian) is the default: it is the format every libopus-backed
/// decoder emits identically, so a whole-stream hash stays bit-exact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SampleFormat {
    #[default]
    #[serde(rename = "s16le")]
    S16le,
    #[serde(rename = "f32le")]
    F32le,
}

impl SampleFormat {
    /// ffmpeg `-f <fmt>` raw output name
    pub fn ffmpeg_fmt(self) -> &'static str {
        match self {
            Self::S16le => "s16le",
            Self::F32le => "f32le",
        }
    }

    /// GStreamer / g2g `audio/x-raw,format=` name
    pub fn gst_format(self) -> &'static str {
        match self {
            Self::S16le => "S16LE",
            Self::F32le => "F32LE",
        }
    }
}

/// Input audio codec. Drives the ffmpeg decoder choice and records the
/// bit-exact policy per codec:
/// - Opus: differential against libopus, where sweeps accept one s16 step
///   per sample, the rounding two libopus builds differ by.
/// - Flac: lossless integer decode, differential across every engine.
/// - Ac3 / Mp2: bit-exact only when every engine decodes through the same
///   libavcodec (ffmpeg's CLI and g2g's FFI); scenarios restrict `engines`
///   to those two.
/// - Aac / Vorbis: not bit-exact across decoders (g2g decodes vorbis via
///   symphonia), determinism (self-comparison) only.
/// - Other: any codec without a bit-exact policy, determinism only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AudioCodec {
    Opus,
    Aac,
    Flac,
    Vorbis,
    Ac3,
    Mp2,
    Other,
}

impl AudioCodec {
    // map an ffprobe `codec_name`, unlisted codecs fall to `Other`
    pub fn from_codec_name(codec_name: &str) -> Self {
        match codec_name {
            "opus" => Self::Opus,
            "aac" => Self::Aac,
            "flac" => Self::Flac,
            "vorbis" => Self::Vorbis,
            "ac3" => Self::Ac3,
            "mp2" => Self::Mp2,
            _ => Self::Other,
        }
    }

    // ac3 / mp2 match only where every engine decodes through the same libavcodec
    pub fn needs_shared_libavcodec(self) -> bool {
        matches!(self, Self::Ac3 | Self::Mp2)
    }

    /// ffmpeg decoder to force so ffmpeg matches the other engines' reference
    /// library. Opus pins libopus (ffmpeg's native opus decoder differs by ~1
    /// LSB in the float->s16 path); every other codec has a single ffmpeg
    /// decoder, so the default is the one the differential is defined against.
    pub fn ffmpeg_decoder(self) -> Option<&'static str> {
        match self {
            Self::Opus => Some("libopus"),
            _ => None,
        }
    }

    /// Codecs whose decode is bit-exact across the engines a scenario names
    /// (see the enum docs for which engines that is per codec). AAC and Vorbis
    /// are not, and must self-compare via determinism.
    pub fn differential_eligible(self) -> bool {
        !matches!(self, Self::Aac | Self::Vorbis | Self::Other)
    }
}

/// Decoded audio target for an `[audio]` scenario. Every engine decodes to this
/// interleaved PCM format / rate / channel count, and the whole stream is
/// hashed for comparison.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Audio {
    pub codec: AudioCodec,
    #[serde(default = "default_rate")]
    pub rate: u32,
    #[serde(default = "default_channels")]
    pub channels: u32,
    #[serde(default)]
    pub format: SampleFormat,
}

fn default_rate() -> u32 {
    48000
}

fn default_channels() -> u32 {
    1
}

impl Scenario {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let mut scenario: Scenario =
            toml::from_str(&text).map_err(|e| Error::Parse(format!("{}: {e}", path.display())))?;
        scenario.validate(path)?;
        // anchor relative input paths to the scenario file, not the cwd
        if let Some(p) = &scenario.input.path
            && p.is_relative()
        {
            let base = path.parent().unwrap_or(Path::new("."));
            scenario.input.path = Some(base.join(p));
        }
        Ok(scenario)
    }

    fn validate(&self, path: &Path) -> Result<()> {
        let at = || path.display();
        if !self.engines.contains(&self.reference) {
            return Err(Error::Parse(format!(
                "{}: reference engine '{}' is not in engines",
                at(),
                self.reference
            )));
        }
        // an encode scenario generates its input from a lavfi source, so it has
        // no corpus / path; every other scenario needs exactly one.
        if self.encode.is_none()
            && !matches!(
                (&self.input.corpus, &self.input.path),
                (Some(_), None) | (None, Some(_))
            )
        {
            return Err(Error::Parse(format!(
                "{}: input needs exactly one of corpus / path",
                at()
            )));
        }
        let modes = self.fault.is_some() as u8
            + self.soak.is_some() as u8
            + self.golden as u8
            + self.determinism.is_some() as u8
            + self.roundtrip.is_some() as u8
            + self.encode.is_some() as u8
            + self.resolution_change as u8
            + self.produce.is_some() as u8;
        if modes > 1 {
            return Err(Error::Parse(format!(
                "{}: fault / soak / golden / determinism / roundtrip / encode / resolution-change / produce are separate modes, use one",
                at()
            )));
        }
        if let Some(enc) = &self.encode {
            if self.video.is_none() {
                return Err(Error::Parse(format!(
                    "{}: an encode scenario needs [video] geometry (it decodes to it)",
                    at()
                )));
            }
            if self.input.corpus.is_some() || self.input.path.is_some() {
                return Err(Error::Parse(format!(
                    "{}: an encode scenario generates its input from a lavfi source; omit [input]",
                    at()
                )));
            }
            if enc.source.trim().is_empty() || enc.encoder.trim().is_empty() {
                return Err(Error::Parse(format!(
                    "{}: an encode scenario needs a non-empty source and encoder",
                    at()
                )));
            }
        }
        if let Some(produce) = &self.produce {
            self.validate_produce(produce)
                .map_err(|e| Error::Parse(format!("{}: {e}", at())))?;
        }
        // golden reads the expected hash from the corpus vector, so it needs one
        if self.golden && self.input.corpus.is_none() {
            return Err(Error::Parse(format!(
                "{}: a golden scenario needs a corpus input (its decoded-md5 is the oracle)",
                at()
            )));
        }
        // audio is an output target, not a mode: it wires into differential /
        // determinism, but never the video-geometry modes.
        if let Some(audio) = &self.audio {
            if self.video.is_some() {
                return Err(Error::Parse(format!(
                    "{}: [video] and [audio] are separate decode targets, use one",
                    at()
                )));
            }
            if self.golden
                || self.encode.is_some()
                || self.roundtrip.is_some()
                || self.resolution_change
            {
                return Err(Error::Parse(format!(
                    "{}: an audio scenario supports the differential / determinism modes, not golden / encode / roundtrip / resolution-change",
                    at()
                )));
            }
            // a cross-engine differential is bit-exact only for codecs defined
            // to decode identically. AAC is not, so it must self-compare
            // (determinism), never differential.
            let differential =
                self.fault.is_none() && self.soak.is_none() && self.determinism.is_none();
            if differential && !audio.codec.differential_eligible() {
                return Err(Error::Parse(format!(
                    "{}: {:?} is not bit-exact across decoders; use a [determinism] scenario, not a cross-engine differential",
                    at(),
                    audio.codec
                )));
            }
        }
        // the overlay round-trip is not bit-exact across engines, so it never
        // composes with a cross-engine compare; determinism self-compares.
        if self.overlay && (self.audio.is_some() || self.determinism.is_none()) {
            return Err(Error::Parse(format!(
                "{}: overlay is only valid on a video [determinism] scenario",
                at()
            )));
        }
        // deinterlace inserts a video filter, so it only composes with the
        // frame-judging differential (per-frame bit-exact compare).
        if self.deinterlace && (self.audio.is_some() || !self.judges_frames()) {
            return Err(Error::Parse(format!(
                "{}: deinterlace is only valid on a frame-judging video differential",
                at()
            )));
        }
        // a differential scenario needs decoded geometry, but it may be probed
        // from the input at run time (ffprobe), so `[video]` is optional here.
        if let Some(fault) = &self.fault {
            fault
                .validate()
                .map_err(|e| Error::Parse(format!("{}: {e}", at())))?;
        }
        if self.outcome_diff {
            if self.fault.is_none() {
                return Err(Error::Parse(format!(
                    "{}: outcome-diff needs a [fault] to corrupt the input",
                    at()
                )));
            }
            if self.engines.len() < 2 {
                return Err(Error::Parse(format!(
                    "{}: outcome-diff needs >= 2 engines to cross-compare outcomes",
                    at()
                )));
            }
        }
        if let Some(soak) = &self.soak
            && soak.iterations < 2
        {
            return Err(Error::Parse(format!(
                "{}: soak iterations must be >= 2",
                at()
            )));
        }
        if let Some(det) = &self.determinism
            && det.runs < 2
        {
            return Err(Error::Parse(format!(
                "{}: determinism runs must be >= 2",
                at()
            )));
        }
        Ok(())
    }

    fn validate_produce(&self, produce: &Produce) -> std::result::Result<(), String> {
        if self.video.is_some() || self.audio.is_some() || self.deinterlace || self.overlay {
            return Err("a produce scenario takes no [video] / [audio] / filter, the validators judge the output".into());
        }
        if produce.validators.is_empty() {
            return Err("a produce scenario needs at least one validator".into());
        }
        if let Some(validator) = produce
            .validators
            .iter()
            .find(|v| !v.accepts(produce.container))
        {
            return Err(format!(
                "validator {} does not check {:?} output",
                validator.name(),
                produce.container
            ));
        }
        if produce.container.is_live() && produce.audio.is_some() {
            return Err("a whip publish is video only".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_size_i420() {
        let v = Video {
            width: 176,
            height: 144,
            format: PixelFormat::I420,
        };
        assert_eq!(v.frame_size(), 176 * 144 * 3 / 2);
        // odd dimensions round chroma planes up, like yuv420p
        let odd = Video {
            width: 177,
            height: 145,
            format: PixelFormat::I420,
        };
        assert_eq!(odd.frame_size(), 177 * 145 + 2 * (89 * 73));
    }

    #[test]
    fn frame_size_422_and_444() {
        let dims = (100, 60);
        let i422 = Video {
            width: dims.0,
            height: dims.1,
            format: PixelFormat::I422,
        };
        // 4:2:2 halves chroma width only
        assert_eq!(i422.frame_size(), 100 * 60 + 2 * (50 * 60));
        let i444 = Video {
            width: dims.0,
            height: dims.1,
            format: PixelFormat::I444,
        };
        assert_eq!(i444.frame_size(), 100 * 60 * 3);
    }

    #[test]
    fn pixel_format_from_pix_fmt() {
        assert_eq!(
            PixelFormat::from_pix_fmt("yuv420p"),
            Some(PixelFormat::I420)
        );
        assert_eq!(
            PixelFormat::from_pix_fmt("yuv422p"),
            Some(PixelFormat::I422)
        );
        assert_eq!(
            PixelFormat::from_pix_fmt("yuv444p"),
            Some(PixelFormat::I444)
        );
        assert_eq!(PixelFormat::from_pix_fmt("nv12"), Some(PixelFormat::Nv12));
        assert_eq!(
            PixelFormat::from_pix_fmt("yuv420p10le"),
            Some(PixelFormat::I420p10)
        );
        assert_eq!(
            PixelFormat::from_pix_fmt("yuv444p12le"),
            Some(PixelFormat::I444p12)
        );
        // packed RGB stays unsupported (not bit-exact across engines)
        assert_eq!(PixelFormat::from_pix_fmt("rgb24"), None);
    }

    #[test]
    fn frame_size_nv12_and_high_bit_depth() {
        // NV12 carries the same byte count as I420 (interleaved chroma, 8-bit)
        let nv12 = Video {
            width: 176,
            height: 144,
            format: PixelFormat::Nv12,
        };
        assert_eq!(nv12.frame_size(), 176 * 144 * 3 / 2);
        // 10-bit 4:2:0 doubles every sample to a 2-byte word
        let p10 = Video {
            width: 176,
            height: 144,
            format: PixelFormat::I420p10,
        };
        assert_eq!(p10.frame_size(), 176 * 144 * 3 / 2 * 2);
        // 12-bit 4:4:4: three full-res planes, 2 bytes each
        let p12 = Video {
            width: 100,
            height: 60,
            format: PixelFormat::I444p12,
        };
        assert_eq!(p12.frame_size(), 100 * 60 * 3 * 2);
    }

    #[test]
    fn parses_and_validates() {
        let toml = r#"
            id = "smoke"
            engines = ["ffmpeg", "gstreamer"]
            reference = "ffmpeg"

            [input]
            path = "clip.h264"

            [video]
            width = 176
            height = 144
            format = "i420"
        "#;
        let s: Scenario = toml::from_str(toml).unwrap();
        s.validate(Path::new("test.toml")).unwrap();
        assert_eq!(s.timeout_secs, 120);
    }

    #[test]
    fn rejects_reference_not_in_engines() {
        let toml = r#"
            id = "bad"
            engines = ["gstreamer"]
            reference = "ffmpeg"
            [input]
            path = "clip.h264"
            [video]
            width = 16
            height = 16
            format = "i420"
        "#;
        let s: Scenario = toml::from_str(toml).unwrap();
        assert!(s.validate(Path::new("test.toml")).is_err());
    }

    #[test]
    fn robustness_scenario_needs_no_video() {
        let toml = r#"
            id = "fuzz"
            engines = ["ffmpeg", "g2g"]
            reference = "ffmpeg"

            [input]
            path = "clip.ts"

            [fault]
            mode = "bit-flip"
            count = 200
        "#;
        let s: Scenario = toml::from_str(toml).unwrap();
        s.validate(Path::new("test.toml")).unwrap();
        assert!(s.is_robustness());
    }

    #[test]
    fn encode_scenario_parses_is_differential_and_needs_video_but_no_input() {
        let toml = r#"
            id = "enc"
            engines = ["ffmpeg", "g2g"]
            reference = "ffmpeg"

            [encode]
            source = "testsrc2=size=352x288:rate=30:duration=2"
            encoder = "libx264"
            args = ["-profile:v", "high"]

            [video]
            width = 352
            height = 288
            format = "i420"
        "#;
        let s: Scenario = toml::from_str(toml).unwrap();
        s.validate(Path::new("test.toml")).unwrap();
        assert!(s.is_encode());
        // an encode run is judged as a plain differential (bit-exact frames)
        assert!(s.judges_frames());
        let enc = s.encode.unwrap();
        assert_eq!(enc.encoder, "libx264");
        assert_eq!(enc.output_ext, "h264");
    }

    #[test]
    fn encode_scenario_rejects_input_and_requires_video() {
        // [input] is generated, so declaring one is an error
        let with_input = r#"
            id = "enc"
            engines = ["ffmpeg", "g2g"]
            reference = "ffmpeg"
            [encode]
            source = "testsrc2=size=16x16:rate=1:duration=1"
            encoder = "libx264"
            [input]
            path = "clip.h264"
            [video]
            width = 16
            height = 16
            format = "i420"
        "#;
        let s: Scenario = toml::from_str(with_input).unwrap();
        assert!(s.validate(Path::new("test.toml")).is_err());

        // no [video] geometry -> error (the decode target is unknown)
        let no_video = r#"
            id = "enc"
            engines = ["ffmpeg", "g2g"]
            reference = "ffmpeg"
            [encode]
            source = "testsrc2=size=16x16:rate=1:duration=1"
            encoder = "libx264"
        "#;
        let s: Scenario = toml::from_str(no_video).unwrap();
        assert!(s.validate(Path::new("test.toml")).is_err());
    }

    #[test]
    fn resolution_change_parses_and_is_its_own_mode() {
        let toml = r#"
            id = "res"
            engines = ["g2g"]
            reference = "g2g"
            resolution-change = true
            [input]
            path = "change.h264"
        "#;
        let s: Scenario = toml::from_str(toml).unwrap();
        s.validate(Path::new("test.toml")).unwrap();
        assert!(s.is_resolution_change());
        // judged by survival + byte total, not per-frame comparison
        assert!(!s.judges_frames());
        // needs no [video]: geometry varies and is probed from the stream
        assert!(s.video.is_none());
    }

    #[test]
    fn resolution_change_excludes_other_modes() {
        let toml = r#"
            id = "res"
            engines = ["g2g"]
            reference = "g2g"
            resolution-change = true
            golden = true
            [input]
            corpus = "x"
        "#;
        let s: Scenario = toml::from_str(toml).unwrap();
        assert!(s.validate(Path::new("test.toml")).is_err());
    }

    #[test]
    fn encode_and_fault_are_mutually_exclusive() {
        let toml = r#"
            id = "enc"
            engines = ["ffmpeg", "g2g"]
            reference = "ffmpeg"
            [encode]
            source = "testsrc2=size=16x16:rate=1:duration=1"
            encoder = "libx264"
            [fault]
            mode = "bit-flip"
            count = 10
            [video]
            width = 16
            height = 16
            format = "i420"
        "#;
        let s: Scenario = toml::from_str(toml).unwrap();
        assert!(s.validate(Path::new("test.toml")).is_err());
    }

    #[test]
    fn outcome_diff_needs_fault_and_two_engines() {
        let ok = r#"
            id = "od"
            engines = ["ffmpeg", "g2g"]
            reference = "ffmpeg"
            outcome-diff = true
            [input]
            path = "clip.h264"
            [fault]
            mode = "nal-payload"
            count = 300
        "#;
        let s: Scenario = toml::from_str(ok).unwrap();
        s.validate(Path::new("test.toml")).unwrap();
        assert!(s.is_outcome_diff() && s.is_robustness());
        // still a robustness run: crash / hang judged, no pixel compare
        assert!(!s.judges_frames());

        // outcome-diff without a [fault] has nothing to corrupt
        let no_fault = r#"
            id = "od"
            engines = ["ffmpeg", "g2g"]
            reference = "ffmpeg"
            outcome-diff = true
            [input]
            path = "clip.h264"
        "#;
        let s: Scenario = toml::from_str(no_fault).unwrap();
        assert!(s.validate(Path::new("test.toml")).is_err());

        // one engine cannot cross-compare an outcome
        let one_engine = r#"
            id = "od"
            engines = ["g2g"]
            reference = "g2g"
            outcome-diff = true
            [input]
            path = "clip.h264"
            [fault]
            mode = "bit-flip"
            count = 100
        "#;
        let s: Scenario = toml::from_str(one_engine).unwrap();
        assert!(s.validate(Path::new("test.toml")).is_err());
    }

    #[test]
    fn audio_differential_parses_with_defaults() {
        let toml = r#"
            id = "opus-diff"
            engines = ["ffmpeg", "gstreamer", "g2g"]
            reference = "ffmpeg"
            [input]
            path = "sine.opus"
            [audio]
            codec = "opus"
        "#;
        let s: Scenario = toml::from_str(toml).unwrap();
        s.validate(Path::new("test.toml")).unwrap();
        assert!(s.is_audio());
        // a plain audio scenario is a differential (judges hashes)
        assert!(s.judges_frames());
        let a = s.audio.unwrap();
        assert_eq!(a.codec, AudioCodec::Opus);
        assert_eq!(a.rate, 48000);
        assert_eq!(a.channels, 1);
        assert_eq!(a.format, SampleFormat::S16le);
    }

    #[test]
    fn audio_determinism_parses_with_explicit_caps() {
        let toml = r#"
            id = "aac-det"
            engines = ["g2g"]
            reference = "g2g"
            [input]
            path = "tone.ts"
            [audio]
            codec = "aac"
            rate = 44100
            channels = 2
            [determinism]
            runs = 3
        "#;
        let s: Scenario = toml::from_str(toml).unwrap();
        s.validate(Path::new("test.toml")).unwrap();
        assert!(s.is_audio() && s.is_determinism());
        let a = s.audio.unwrap();
        assert_eq!((a.codec, a.rate, a.channels), (AudioCodec::Aac, 44100, 2));
    }

    #[test]
    fn aac_cross_engine_differential_is_rejected() {
        // AAC is not bit-exact across decoders, so a plain (differential) audio
        // scenario on it must fail validation.
        let toml = r#"
            id = "aac-diff"
            engines = ["ffmpeg", "g2g"]
            reference = "ffmpeg"
            [input]
            path = "tone.ts"
            [audio]
            codec = "aac"
        "#;
        let s: Scenario = toml::from_str(toml).unwrap();
        assert!(s.validate(Path::new("test.toml")).is_err());
    }

    #[test]
    fn audio_rejects_video_and_video_modes() {
        // video + audio together
        let both = r#"
            id = "x"
            engines = ["ffmpeg"]
            reference = "ffmpeg"
            [input]
            path = "c.opus"
            [audio]
            codec = "opus"
            [video]
            width = 16
            height = 16
            format = "i420"
        "#;
        assert!(
            toml::from_str::<Scenario>(both)
                .unwrap()
                .validate(Path::new("t.toml"))
                .is_err()
        );
        // audio + a video-geometry mode
        let with_golden = r#"
            id = "x"
            engines = ["ffmpeg"]
            reference = "ffmpeg"
            golden = true
            [input]
            corpus = "c"
            [audio]
            codec = "opus"
        "#;
        assert!(
            toml::from_str::<Scenario>(with_golden)
                .unwrap()
                .validate(Path::new("t.toml"))
                .is_err()
        );
    }

    #[test]
    fn deinterlace_parses_on_a_video_differential_only() {
        let ok = r#"
            id = "deint"
            engines = ["ffmpeg", "g2g"]
            reference = "ffmpeg"
            deinterlace = true
            [input]
            path = "interlaced.h264"
            [video]
            width = 352
            height = 288
            format = "i420"
        "#;
        let s: Scenario = toml::from_str(ok).unwrap();
        s.validate(Path::new("t.toml")).unwrap();
        assert!(s.deinterlace && s.judges_frames());

        // golden is not frame-judging, so deinterlace must be rejected
        let with_golden = r#"
            id = "deint"
            engines = ["ffmpeg"]
            reference = "ffmpeg"
            deinterlace = true
            golden = true
            [input]
            corpus = "c"
        "#;
        let s: Scenario = toml::from_str(with_golden).unwrap();
        assert!(s.validate(Path::new("t.toml")).is_err());

        // audio decodes no frames to filter
        let with_audio = r#"
            id = "deint"
            engines = ["ffmpeg"]
            reference = "ffmpeg"
            deinterlace = true
            [input]
            path = "c.opus"
            [audio]
            codec = "opus"
        "#;
        let s: Scenario = toml::from_str(with_audio).unwrap();
        assert!(s.validate(Path::new("t.toml")).is_err());
    }

    #[test]
    fn audio_codec_bit_exact_policy() {
        // lossless / integer / shared-libavcodec codecs may cross-compare
        for c in [
            AudioCodec::Opus,
            AudioCodec::Flac,
            AudioCodec::Ac3,
            AudioCodec::Mp2,
        ] {
            assert!(c.differential_eligible(), "{c:?}");
        }
        // float decoders with no shared reference library self-compare only
        assert!(!AudioCodec::Aac.differential_eligible());
        assert!(!AudioCodec::Vorbis.differential_eligible());
        assert!(!AudioCodec::from_codec_name("mp3").differential_eligible());
        assert_eq!(AudioCodec::from_codec_name("flac"), AudioCodec::Flac);

        let toml = r#"
            id = "vorbis-diff"
            engines = ["ffmpeg", "g2g"]
            reference = "ffmpeg"
            [input]
            path = "tone.ogg"
            [audio]
            codec = "vorbis"
        "#;
        let s: Scenario = toml::from_str(toml).unwrap();
        assert!(s.validate(Path::new("t.toml")).is_err());
    }

    #[test]
    fn differential_without_video_is_allowed_and_geometry_probed_at_runtime() {
        let toml = r#"
            id = "auto-geom"
            engines = ["ffmpeg", "gstreamer"]
            reference = "ffmpeg"
            [input]
            path = "clip.264"
        "#;
        let s: Scenario = toml::from_str(toml).unwrap();
        // valid at load; geometry comes from ffprobe when the run resolves it
        s.validate(Path::new("test.toml")).unwrap();
        assert!(s.judges_frames() && s.video.is_none());
    }

    #[test]
    fn produce_scenario_parses_and_rejects_a_validator_for_another_container() {
        let ok = r#"
            id = "mkv"
            engines = ["g2g", "ffmpeg"]
            reference = "ffmpeg"
            [input]
            path = "src.mp4"
            [produce]
            container = "mkv"
            video = "h264"
            audio = "opus"
            validators = ["ffprobe", "mkvalidator"]
        "#;
        let s: Scenario = toml::from_str(ok).unwrap();
        s.validate(Path::new("t.toml")).unwrap();
        assert!(s.is_produce() && !s.judges_frames());
        assert!(s.produce.unwrap().encode_video);

        let wrong_validator = ok.replace("mkvalidator", "tsduck");
        let s: Scenario = toml::from_str(&wrong_validator).unwrap();
        assert!(s.validate(Path::new("t.toml")).is_err());

        let with_video = format!("{ok}\n[video]\nwidth = 16\nheight = 16\nformat = \"i420\"\n");
        let s: Scenario = toml::from_str(&with_video).unwrap();
        assert!(s.validate(Path::new("t.toml")).is_err());
    }
}
