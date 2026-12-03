# g2g test campaign

Everything thrown at glass2glass through this harness and alongside it, so a
stability challenge can be answered from one place. Each technique lists how to
reproduce it and what it found. Bugs found are fixed in the g2g repo with
regression tests; commit hashes are in that repo's history.

## Techniques

### 1. Differential decode (bit-exact)
Decode the same stream on ffmpeg, GStreamer, and g2g; require per-frame MD5
equality. With 3+ engines a majority vote names the outlier. A divergence is a
real decoder bug.
```
calliope run scenarios/h264-decode-smoke.toml
```
Video surface: raw h264 (4:2:0 / 4:2:2 / 4:4:4, progressive and field-coded
tff), h265 (8/10-bit, raw + mp4), av1 (ivf + mp4), interlaced mpeg2 in program
stream and transport stream (the DVD path: ps demux, per-picture pts synthesis,
mpeg2 decode), h264 in matroska (avcc to annex-b) and mpeg-ts. Result: clean
after two fixes (bugs 5 and 6 below, both found by this pass).

### 2. Golden conformance
Decode Fluster conformance vectors and assert each engine's whole output matches
the official `decoded-md5`. No reference engine; an absolute oracle.
```
calliope conformance --corpus corpus/vectors.toml
```
Corpus: 945 vectors (AV1 242, VP9 305, HEVC 196, AVC 135, VP8 61). Result: clean.

Method: Fluster's `result` is a plain MD5 of the whole raw decoded file
(`utils.py::file_checksum`, 64KiB chunks) from the codec's software reference
decoder (H.264 = `ldecod` JM, `h264_jct_vt.py`; AV1 = `aomdec`), written as
`-f rawvideo` in `output-format`. calliope reproduces this exactly: decode with
`-vf format=<fmt> -f rawvideo`, MD5 the file. The method is identical, so no
recalibration was needed beyond the import source.

Import only from canonical Fluster (github.com/fluendo/fluster); its H.264 JM
hashes reproduce under ffmpeg. Do NOT import the gstreamer-CI `visl_references`
fork: those are VISL V4L2-stateless driver hashes, not reproducible by a plain
rawvideo md5 (a full JVT-AVC_V1 import once scored 0/135). The suite JSON names
no reference decoder, so `corpus-import` guards on the source path: any component
containing `visl` errors out (override with `--allow-driver-fork`).

Validated (canonical JVT-AVC_V1, 5 cached vectors, all engines golden ok):
AUD_MW_E, BA1_Sony_D, CABA1_Sony_D, CVWP1_TOSHIBA_E, MR1_BT_A. ffmpeg 5/5,
gstreamer 5/5, g2g 5/5. A fresh canonical re-import showed zero hash drift from
the committed corpus.

Hardware decoders: NVDEC and VulkanVideoDec on an RTX 2080 Ti run every night
(the gate in README.md, results in `conformance/rtx2080ti.json`). VulkanVideoDec on
RADV (Rembrandt integrated GPU, Mesa 25.3.6) was run by hand at g2g a2c0e70d
(M1805) with `G2G_PLUGIN_FEATURE_RANK=vulkanvideodec:max`. No vector is silent,
crashes or times out, and every refusal names its reason.

| Suite | RADV pass | RADV refused |
| :--- | ---: | ---: |
| JVT-AVC_V1 | 99 | 36 |
| JCT-VC-HEVC_V1 | 142 | 5 |
| JCT-VC-RExt (4:2:2, 4:4:4) | 2 | 39 |
| VP9 and VP9 high (no Vulkan VP9 path) | 0 | 311 |
| AV1 | 240 | 0 |

### 3. Robustness fuzzing + minimizer
Corrupt input (`[fault]`: bit-flip / truncate / byte-drop / nal-payload) and
require every engine to degrade gracefully (no crash / hang). Shrink any crash
to a minimal reproducer.
```
calliope run scenarios/h264-nal-payload-fuzz.toml
calliope minimize --engine g2g --input runs/<scenario>/input.corrupted
```
Result: clean (see 6 for the ASan-instrumented volume run).

### 4. Soak + determinism
Repeat a run and fail on any crash / hang (`[soak]`); run each engine repeatedly
and require byte-identical output, including g2g's `--threads` variant
(`[determinism]`). Result: clean.

### 5. Roundtrip + encode-differential + resolution-change
- roundtrip: g2g decodes and re-encodes; ffmpeg PSNR-checks the result. Encoder
  smoke test.
- encode: ffmpeg encodes a lavfi source; engines bit-exact decode it, feeding
  decoders feature combos the corpus lacks.
- resolution-change: decode a stream whose geometry switches mid-playback;
  require survival and the expected decoded byte total (per-frame sizes from
  ffprobe). Targets g2g's caps / buffer renegotiation.
```
calliope run scenarios/h264-x264enc-roundtrip.toml
calliope run scenarios/h264-ffmpeg-encode-diff.toml
calliope run scenarios/h264-resolution-change.toml
```
Result: clean.

### 6. AddressSanitizer build + robustness fuzz loop
Build g2g-launch under ASan (malloc interception catches heap overflow /
use-after-free process-wide, including the system libav it calls), then fuzz it
with seeded corruption over real streams (h264/h265/ts/av1) and minimize any
crash.
```
tools/build-g2g-asan.sh
CALLIOPE_G2G_LAUNCH=~/.local/bin/g2g-launch-asan tools/fuzz-g2g.sh
```
Volume: 6400 fuzz runs (nal-payload + bit-flip). Result: clean.

### 7. ASan over the conformance corpus
Run the golden conformance corpus with the ASan g2g-launch so memory bugs abort
on well-formed input, not just corrupted streams.
```
CALLIOPE_G2G_LAUNCH=~/.local/bin/g2g-launch-asan \
ASAN_OPTIONS=abort_on_error=1:detect_leaks=0 \
  calliope conformance --engines g2g --limit 150
```
Coverage: 150 AV1 vectors (incl. 10-bit, exercising g2g's native dav1d path).
Result: clean.

### 7b. LeakSanitizer over the conformance corpus
The ASan runs above set `detect_leaks=0` (a decoder that exits mid-stream on a
fault leaves expected allocations). A clean whole-stream conformance decode
should free everything, so run the corpus once with leak detection ON: any
report is a real leak in g2g's own code or the libav it drives.
```
tools/build-g2g-asan.sh
tools/lsan-g2g.sh              # runs conformance with ASAN_OPTIONS=detect_leaks=1
```
Result: clean (60 AV1 vectors, no leak reported).

### 8. Coverage-guided fuzzing (cargo-fuzz)
In-process libFuzzer + ASan on g2g's own pure-Rust parsers of untrusted input.
Targets live in the g2g repo at `g2g-plugins/fuzz/`.
```
cd <g2g>/g2g-plugins/fuzz && ./gen-seeds.sh      # seed corpora (once)
cd <g2g>/g2g-plugins && cargo +nightly fuzz run <target> -- -max_total_time=600
```
Targets, all g2g-owned parsers of untrusted bytes:
- containers: mp4_streams, matroska, flv, ogg, mpegts
- captions: cea_cdp
- network / RTP: rtp_depay, flexfec, ulpfec (ULPFEC single-loss recovery over a
  decoder fed length-prefixed media / repair packets), rtx (RFC 4588 retransmit:
  header-offset walk + OSN unwrap / re-wrap), rtpjitter (reorder buffer: RTP
  header parse + deadline bookkeeping over a monotonic clock), st2110_dedup,
  rtcp, st2110anc (ST 2110-40 / SMPTE 291 ancillary depacketization: the 10-bit-
  word bit reader + parity / checksum over an RFC 8331 datagram)
- WebRTC / signalling: sdp (session description), rtcp (control channel),
  turn_stun (hand-rolled TURN / STUN over untrusted UDP: ChannelData + DATA-
  INDICATION framing and the XOR-PEER / XOR-MAPPED-ADDRESS + ERROR-CODE attribute
  walk the relay data plane runs on inbound datagrams, RFC 5766 / 8489)
- ST 2110 SDP: st2110sdp (the media / rtpmap / fmtp / ptp session-description
  text a -20/-30/-40 receiver configures from)
- streaming protocol: rtmp_handshake, rtmp_chunk (server-side chunk-stream
  reassembly + AMF0 command parsing a malicious publisher reaches post-handshake,
  via a `#[cfg(fuzzing)]` shim that forces the Streaming state), srt (SRT control /
  handshake CIF / NAK range-list + data-packet headers), rtsp (RTSP request line +
  headers + content-length framing)
- codec bitstream: h264parse, h265parse, av1parse, vp9parse, vp8parse, aacparse,
  opusparse (SPS / PPS / OBU / ADTS / TOC; the per-frame hand-written bit
  readers, reached via a `#[cfg(fuzzing)] pub fn fuzz_parse` shim in each module)
- containers (element-driven): ivfdemux (DKIF header + 12-byte frame headers),
  fmp4 (fragmented-MP4 / CMAF: moof / traf / trun / senc box parsing the HLS-
  fMP4 path runs, distinct from the progressive mp4_streams box parser). Both are
  async demux elements, so a `#[cfg(fuzzing)] fuzz_parse` shim drives the real
  `process` path over a no-op sink via a spin `block_on` (they parse buffered
  bytes into a synchronous sink, never awaiting real IO).
- content sniffing: typefind (container magic probes + Annex-B / text detection
  FileSrc runs on any input's leading bytes)
- crypto keying: srtcrypto (SRT KM control-message parse: header layout, wrapped-
  key length, salt, unwrapped under a fixed passphrase; gates hard on the KM
  magic / version, so it wants a valid-KM seed for depth)
- text / manifest: subparse (SRT / WebVTT / SSA-ASS / TTML subtitle text, byte vs
  char-boundary slicing), hls (m3u8 playlist tags / attributes). Attacker text fed
  as `from_utf8_lossy`; the fuzzer reached every format from an empty corpus.
- pipeline description: parse_launch (the gst-launch-style element / property /
  caps / link / bin text parser the g2g-capi `g2g_pipeline_launch` C entry
  forwards after its NUL / UTF-8 checks; parse only, no execution)

`gen-seeds.sh` rebuilds the corpora for the magic-gated formats (demuxers via
ffmpeg, rtmp C1/S1 via the `seedgen` helper) plus real elementary streams for the
codec parsers; the rest self-bootstrap. `ivfdemux` / `fmp4` / `srtcrypto` gate on
a magic / box structure, so `gen-seeds.sh` builds a real IVF, a fragmented MP4,
and a structurally valid KM message (garbage wrapped key, clears every header
gate into PBKDF2 + AES-KW). The fuzz crate builds with `std, rtmp, srt, webrtc`
so `srtcrypto` and `turn_stun` compile; the `webrtc` set pulls str0m + reqwest, a
heavier one-time build. Findings: **3 bugs** (see below). Everything else clean
over multi-minute-to-15-minute runs. The targets added in this pass (ulpfec, rtx,
rtpjitter, turn_stun, st2110sdp, ivfdemux, fmp4, typefind, srtcrypto) each ran a
full 600 s campaign, all clean, no crash / panic / leak, no artifacts. Final
coverage: fmp4 768, st2110sdp 634, ulpfec 594, turn_stun 572, typefind 278,
rtpjitter 247, srtcrypto 222, ivfdemux 168, rtx 78.

### 9. Miri (undefined behavior / data races)
Interpret g2g-core's unsafe (pools, SPSC ring, runtime) under Miri to catch
aliasing / stacked-borrows UB and data races that ASan and fuzzing miss. Miri
can't run C FFI, so this is scoped to g2g-core.
```
tools/miri-g2g.sh
```
Coverage: 202 g2g-core tests (`std` + `multi-thread`). Result: no UB, no data
races, no leaks. Miri runs one interleaving; loom (technique 11) explores them
all for the SPSC ring.

### 11. loom (exhaustive concurrency model check)
Model-check g2g-core's one hand-written cross-thread lock-free primitive, the
`SpscFrameRing` (an ISR-to-pipeline capture ring using a no-CAS Acquire/Release
head/tail protocol), under every thread interleaving. Its atomics + `UnsafeCell`
route through `crate::sync`, which swaps in loom's primitives under `--cfg loom`;
the normal / no_std build is unchanged (a zero-cost `core` wrapper). A producer
thread fills the ring while a consumer drains it with backpressure, and loom
verifies no interleaving lets the two touch a slot concurrently, loses,
duplicates, or reorders a frame. The other "primitives" (`slot`, channels,
memory refcounts) delegate to `ArcSwap` / `spin::Mutex` / `Arc`, whose lock-free
logic is upstream and already model-checked, so they are out of scope.
```
tools/loom-g2g.sh
```
Coverage: the SPSC producer/consumer handoff at `LOOM_MAX_PREEMPTIONS=3`. A
negative control (neutering the ring's full check) makes loom report a
"Concurrent read and write" causality violation, confirming the check has teeth.
Result: clean, no interleaving violates the protocol.

### 12. ThreadSanitizer (data races under real threads)
Miri and loom never run true parallel code: Miri interprets one interleaving,
loom model-checks the SPSC ring exhaustively but abstractly. TSan runs g2g-core's
`multi-thread` tests (which spawn the real producer / consumer threads) natively
under `-Zsanitizer=thread` (+ `-Zbuild-std` so std is instrumented), catching
races at runtime. Scoped to g2g-core: TSan can't instrument the C libav, so the
whole-pipeline race surface stays with loom + Miri + the deterministic
differential runs.
```
tools/tsan-g2g.sh
```
Coverage: 202 g2g-core tests (`std` + `multi-thread`) under TSan. Result: clean,
no data race reported.

### 10. Corrupt-input differential (decode-outcome divergence)
Corrupt the input (`[fault]`) and, with `outcome-diff = true`, cross-compare each
engine's decode *outcome* against the reference, not just crash / hang. A pixel
compare is meaningless on corrupt input (error concealment is
implementation-defined), so the signal is structural:
- **crash / hang**: fails the run, same bar as robustness.
- **LENIENT**: g2g decoded a stream ffmpeg refused. The too-lenient-parser class
  where memory bugs hide (the untrusted-input parsing the found bugs live in). The
  headline finding.
- **stricter**: g2g refused a stream ffmpeg decoded. Interop, lower value.

Divergences are advisory triage (only crash / hang fails); the driver sweeps
seeds / inputs and saves each LENIENT reproducer plus the corrupted bytes.
```
calliope run scenarios/h264-outcome-diff.toml
CALLIOPE_G2G_LAUNCH=~/.local/bin/g2g-launch-asan tools/outcome-diff-g2g.sh
```
Volume: 1000 runs (4 fault modes x local corpus x 25 seeds). Result: no crash /
hang. Two LENIENT splits, both triaged to a false positive: ffmpeg's CLI rejects
a corrupt raw HEVC elementary stream at its demux probe ("Invalid data found"),
while g2g's decodebin framer is more permissive, decodes it, and safely skips the
invalid NALUs. g2g is more robust there, not unsafely lenient. Caveat: for raw
elementary streams the oracle's accept/reject signal includes this demux-boundary
strictness gap; it is sharpest on g2g's native parsers (e.g. dav1d AV1) and on
container inputs where both sides run a real demuxer.

### 13. Audio decode differential + determinism
Decode compressed audio to normalized interleaved PCM and hash the whole stream
(frame boundaries differ across decoders, so per-frame md5 is wrong). The
bit-exact policy is per codec: opus cross-compares across libopus integer-api
engines, where a sweep accepts one s16 step per sample because two libopus
builds round differently; flac is lossless and cross-compares everywhere (raw .flac + ogg-flac);
ac3 / mp2 cross-compare ffmpeg vs g2g only (both decode through the same
libavcodec, gstreamer may plug a52dec); AAC and vorbis (g2g decodes via
symphonia) are not bit-exact across decoders, so they self-compare
(determinism), as does chained-ogg opus (see the quirks below).
```
calliope run scenarios/opus-decode-diff.toml       # gstreamer + g2g
calliope run scenarios/flac-decode-diff.toml       # all three engines
calliope run scenarios/ac3-ts-decode-diff.toml     # ffmpeg + g2g
calliope run scenarios/mp2-ts-decode-diff.toml
calliope run scenarios/vorbis-determinism.toml
calliope run scenarios/opus-chained-determinism.toml
calliope run scenarios/aac-determinism.toml
```
Result: all clean. The opus differential initially **failed**, naming g2g as the
outlier (bug 4 below, plus a one-sample loss in g2g's identity `audioresample`),
fixed in g2g M750/M751. The ac3 differential then **failed** on ~75% of samples,
exposing g2g's float->s16 conversion (bug 6 below, fixed M937).

Reference quirks found while re-validating (2026-08-06): ffmpeg n8.x's libopus
wrapper decodes float internally and quantizes itself, drifting +-1 lsb from the
libopus integer api on ~7% of samples (gstreamer == g2g, ffmpeg the outlier, in
both s16 and float output), so the opus differential is now gstreamer vs g2g.
gstreamer's static decodebin stops at a chained-ogg boundary (not-linked on the
second serial), so the chained scenario is g2g determinism only; g2g decoding
both chain links (4.0s from 2x2s) was hand-verified against ffmpeg's length.

### 14. Deinterlace differential (filter stage, bit-exact)
A `deinterlace = true` scenario inserts each engine's single-rate yadif between
decode and the raw dump (ffmpeg `yadif=mode=send_frame:parity=tff:deint=all`,
g2g `deinterlace method=yadif mode=interlaced`), then judges the deinterlaced
frames with the normal per-frame compare. g2g's kernel is a port of ffmpeg's,
so the output must stay bit-exact; the input is field-coded (tff) h264.
```
calliope run scenarios/yadif-deinterlace-diff.toml
```
Result: clean, g2g bit-exact with ffmpeg over 50 frames. Reference quirk:
gstreamer's `deinterlace method=yadif fields=top mode=interlaced` emitted 52
frames for these 50 and diverged from frame 0, so it stays out of the scenario
(the 3-engine run named it the outlier, conclusively).

### 15. Real-world corpus differential (fate-suite + gst-medias)
Every file in the ffmpeg fate-suite and the gst-integration-testsuites medias
that ffprobe finds a video or audio stream in is imported as a corpus vector,
and `calliope sweep` runs one scenario per stream on ffmpeg, GStreamer and g2g
with ffmpeg as the reference. Planar YUV video gets the per-frame differential
and the bit-exact audio codecs the whole-stream differential. Packed video and
the other audio codecs get a determinism run. When ffmpeg rejects a file the
decode outcome is the oracle.
```
calliope sweep --corpus corpus/fate-suite.toml --title fate-suite --report runs/fate-suite.json
calliope sweep --corpus corpus/gst-medias.toml --title gst-medias --report runs/gst-medias.json
python3 -I tools/sweep-triage.py runs/fate-suite.json fate-suite \
  "master a988298b built with linux-full minus vaapi, pipewire and portal in release" triage/fate-suite.md
```
`tools/sweep.sh <g2g checkout> <runs dir>` moves both checkouts to
origin/master, builds them, runs both trees in decode and then seek mode at
`--jobs 40`, and prints the scenarios whose class moved into a g2g class since
the last finished run in `<runs dir>`, with both runs' revisions. Both checkouts
must be clean. On the sweep host it runs detached, about 30 minutes:
```
setsid nohup ~/src/calliope-sweep/tools/sweep.sh ~/src/g2g-sweep ~/tmp/sweeps </dev/null >~/tmp/sweeps.log 2>&1 &
```
Volume: fate-suite 2221 files, 2411 scenarios (25 minutes at `--jobs 3`).
gst-medias 218 files, 284 scenarios (6 minutes). One gst-medias file has a
space in its name and is skipped. g2g-launch is linux-full in release. The
first sweep ran g2g master 42c0a809. The current one runs a988298b without
vaapi, pipewire and portal, which do not build on the Fedora 44 sweep host,
and with `ffmpeg-long-tail`, the libavcodec fallback for codecs g2g has no
typed caps for.

Result at 42c0a809: 948 fate-suite and 149 gst-medias scenarios agreed, and
262 failed from 22 g2g bugs. All 22 are fixed (bugs 7 to 28 below). The
re-sweeps at e4629017 and 5f25e5b8 found four more, also fixed (29 to 32).

The sweep at b84a510a found 13 more, fixed in M1562 to M1582 (38 to 57).
The sweep at 6c675bef found 3 more and checking them by hand found a fourth,
fixed in M1583 to M1586 (59 to 62). The sweep at a988298b found one more,
fixed in M1615 (63).

Result at a988298b, fate-suite: 1225 scenarios agree. Of the other 1186,
3 are bug 63, 857 are codecs, containers or pixel formats g2g does not
support, 102 are harness limits, 37 are reference quirks, 4 are a known
difference, 180 are GStreamer-only failures and 3 are open. gst-medias: 238
agree. Of the other 46, 34 are unsupported, 3 reference quirks and 9
GStreamer-only. Against 388309f4 only the 3 scenarios of bug 63 stopped
matching ffmpeg. M1593 to M1600 moved 13 fate-suite scenarios out of
unsupported, and g2g now matches ffmpeg on the cut last chunk of 3 truncated
AVI files and on VC-1 in ISMV.

Open: an MPEG-4 Studio profile stream decodes to different samples than
ffmpeg with the same libavcodec, `mov/empty_edit_5s.mp4` has decode errors
from frame 0 where even ffmpeg's threaded and single-thread decodes differ,
and a progressive 4:4:4 JPEG fails in MjpegDec.

Known difference: ffmpeg 8 crops to the MOV `clap` clean aperture (4
scenarios). g2g follows gstreamer and does not crop.

Harness limits: 10 resolution-changing streams cannot be hashed at one
geometry, and g2g is bit-exact with `ffmpeg -noautoscale` on all of them.
GStreamer pads raw rows to 4 bytes or changes resolution mid-stream, so 88 of
its dumps do not split into frames. Determinism scenarios pin I420, so the g2g
adapter inserts `videoconvert` when a scenario has no `[video]` table. Without
it every packed-RGB decoder (PNG, APNG) fails the capsfilter.

Reference quirks: ffmpeg decodes the truncated last AC-3 or MP2 frame where
GStreamer and g2g drop it, and g2g is bit-exact over every common sample. ffmpeg
sniffs S/PDIF AC-3 inside a PCM WAV. Opus is not bit-exact across any two of
the three engines on the RFC 6716 vectors. ffmpeg n8.1 decodes neither
animated WebP, H.264 data partitioning nor `probe-format/mp3-with-art`.

### 16. Output validators and browser playback
A scenario with a `[produce]` table has each engine encode or remux one input
into a container, then external validators judge the file or live stream it
wrote. There is no reference decode: the validator is the oracle. The input is
`local-corpus/produce-src.mp4`, 12 s of 320x240 h264 at 25 fps (300 frames) with
48 kHz aac, plus an h265 copy for the remux scenario. g2g re-encodes with
`x264enc backend=software` or `av1enc` (rav1e), ffmpeg with libx264 or
libsvtav1. ffmpeg's output is the control, so a validator failure its output
shares is reported as advisory.

The validators: ffprobe decodes every frame and checks the codecs, the video
frame count, every frame interval against the input's 40 ms, and that HLS
EXTINF durations add up to the media duration. GPAC MP4Box `-info` reports box
parse errors and checks for a CMAF brand on CMAF output. mkvalidator 0.6.0
checks matroska. TSDuck `tsp` with the analyze and pcrextract plugins checks
sync, transport errors, continuity, PTS/DTS/PCR leaps and a PCR interval of at
most 100 ms, on each HLS segment separately. The DASH-IF conformance tool runs
its MPD schema and Schematron checks plus the IOP MPD and segment modules.
Headless Chromium driven by Playwright plays HLS with hls.js and DASH with
dash.js, reads a WHIP publish back over WHEP through mediamtx, and decodes mp4,
fragmented mp4 and CMAF files with WebCodecs after mp4box.js demuxes them. A
file has to render all 300 frames, a live read at least half the frames of a
6 s window. Apple's mediastreamvalidator is wired in for both HLS scenarios but
runs on macOS only, so it was skipped on this Linux host.
```
tools/validators/mediamtx.sh
CALLIOPE_MP4BOX=$PWD/tools/validators/mp4box.sh CALLIOPE_TSP=$PWD/tools/validators/tsp.sh \
    calliope run scenarios/*-produce.toml
```
Volume (2026-10-18): 12 scenarios, 23 engine runs, g2g-launch from g2g master
42c0a809 (linux-full, release). ffprobe n8.1.2, mkvalidator 0.6.0 (built from
source) and TSDuck 3.44-4676 (unpacked from the Fedora 43 RPM) ran natively.
MP4Box (GPAC 26.08-DEV-rev192, `docker.io/gpac/ubuntu`), the DASH-IF tool
(commit e311ec6, built into a local image) and mediamtx v1.21.2 ran from podman.
The browser was Chrome for Testing 153.0.8010.12 under playwright-core 1.64.1,
with hls.js 1.7.3, dash.js 5.2.1 and mp4box.js 2.4.1.

Result: g2g fails four checks, all open in g2g at 42c0a809. ffprobe flags the
first frame interval of every g2g mp4 output that re-encodes (mp4, fmp4, CMAF,
HLS fmp4, AV1 mp4): frame 1 starts 33.333 ms after frame 0. mp4mux gives a
first sample without a duration 1/30 s, and the encoders set none. The h265
remux, whose samples carry the demuxer's duration, passes. ffprobe also flags
g2g's HLS fmp4 playlist: its EXTINF values sum to 24.024 s for 12 s of media,
because hlssink adds the video and audio durations of a segment together (a
video-only run lists 11.993 s). mkvalidator fails g2g's matroska: Info has no
MuxingApp or WritingApp, and the EBML header says DocTypeVersion 2 while the
opus TrackEntry carries CodecDelay and SeekPreRoll, which need version 4.
g2g's mpegtsmux has no Opus mapping, so the TS opus scenario stops with
CapsMismatch after negotiation accepted `audio/x-opus`.

Everything else passes on g2g output. MP4Box finds no box errors in any g2g
mp4, fmp4, CMAF, AV1 or h265 file. TSDuck finds nothing in g2g's TS or in any
of its HLS TS segments. mkvalidator's only other notes are warnings: no
SeekHead, and clusters that start on a non-keyframe (ffmpeg's file has one of
those too). The browser renders all 300 frames of g2g's mp4, fmp4, CMAF and AV1
files and of both HLS variants (hls.js plays through the wrong EXTINF values),
and reads 120 frames over WHEP from g2g's `webrtcsink` (ffmpeg: 134, minimum
75). g2g has no DASH packager, so the DASH-IF tool and dash.js ran on ffmpeg's
output only. dash.js renders all 300 frames. The DASH-IF tool fails ffmpeg's
manifest on one Schematron rule: the first video SegmentTimeline entry lasts
10 s and `maxSegmentDuration` says 5 s. ffmpeg's output passes every other
validator.

A manual probe beside the scenarios found a fifth g2g bug. Fragmented mp4mux
writes `trun` without composition offsets, so h264 with B-frames remuxed into
fmp4 gets pts equal to dts in decode order and plays out of order. No scenario
catches it: g2g's x264enc output has no B-frames, and the interval check sorts
pts.
### 17. Canary (24/7 public streams)
`calliope canary` keeps g2g pipelines decoding live streams and restarts each
one when it exits or decodes no frame for 30 s. Once a minute it appends frames,
fps, decoder latency, RSS and restart count per pipeline to a jsonl log, and it
writes a status page. The self-hosted tier decodes a looped 720p30 h264 clip
that mediamtx and an ffmpeg feeder serve on the same host over RTSP, HLS, SRT
and WebRTC (WHEP), so a failure there is g2g's. The public tier pulls third-party streams. The
deploy is a podman image under user systemd units, see the Canary section of
the README.
```
tools/canary-image.sh ~/src/glass2glass
tools/canary-deploy.sh local
```
Volume: a 5.5 minute foreground run, then a 40 minute run of the deployed units
on the dev box (2026-10-18, 40 samples per pipeline), seven pipelines. The image
carries `g2g-launch` built from g2g 439f4e31. Latency is the decoder's p50
`process()` time as g2g's power-of-two histogram bucket, not glass-to-glass
latency.

Result: the supervisor works. A `SIGKILL` of a running `g2g-launch` was
restarted within a second, logged as an incident with cause signal 9, and closed
2 s later when frames flowed. Finished VOD playlists restarted without an
incident. The publish timer copied the page every 5 minutes. Over the 40 minutes
the whole canary container used 44% of one core on average (59% peak) and
236 to 452 MB.

Five pipelines decoded every interval. `baseline-rtsp` (30 fps, RSS 25 to 53 MB,
decoder p50 4.2 ms) and `baseline-hls` (30 fps, 73 to 119 MB, 0.5 ms) each
restarted twice at startup, when mediamtx returned 404 before the feeder had
published. The public `unified-live-hls` (25 fps, 65 to 110 MB, 0.5 ms),
`mux-vod-hls` (480p60, 56 to 110 MB, 0.3 to 1.0 ms) and `apple-vod-hls` (30 fps,
38 to 82 MB, 0.3 ms) never restarted.

Two pipelines found g2g bugs. `baseline-srt` was up in 14 of 40 intervals with
13 stall restarts: each run delivers about 8192 SRT packets (about 30 s of this
clip) and then no more, while ffmpeg's own SRT listener receives the same push
for 2 minutes without a gap. The count matches the 8192 packet flow window g2g
advertises in its handshake. The public `strba-rtsp` webcam
(`rtsp://stream.strba.sk:1935/strba/VYHLAD_JAZERO.stream`, h264 1280x720) was
up in 0 of 40 intervals with 16 restarts: every run fails negotiation with
`RtspSrc -> NalParse: video/x-h264,width=1280,height=720 cannot fixate` and
exits `CapsMismatch`. The stream's SPS carries no frame rate (ffprobe reports
`avg_frame_rate=0/0`). No public SRT stream is in the config because g2g's
`srtsrc` only listens.

Second run: 25 minutes of the deployed units on the dev box (2026-10-18, 25
samples per pipeline), eight pipelines. The image carries `g2g-launch` built
from g2g a69dac41 with the `webrtc` feature. The feeder clip is now encoded
without B-frames, because mediamtx closes a WebRTC session on H.264 with
B-frames. The canary container used 57% of one core averaged over the run and
407 to 441 MB.

Seven pipelines decoded every interval. `baseline-srt` (30 fps, RSS 82 to 100
MB, decoder p50 0.5 ms) never restarted and opened no stall incident. The public
`strba-rtsp` webcam now decodes (10 to 12 fps, 26 to 45 MB, 2.1 to 4.2 ms) and
never restarted. `baseline-rtsp` (30 fps, 23 to 42 MB, 4.2 ms) and
`baseline-hls` (30 fps, 90 to 112 MB, 0.5 ms) again restarted twice at startup
on mediamtx's 404. `unified-live-hls` (25 fps, 89 to 111 MB, 0.5 ms),
`mux-vod-hls` (480p60, 84 to 109 MB, 0.3 to 0.5 ms) and `apple-vod-hls` (30
fps, 60 to 83 MB, 0.3 ms) never restarted.

The new `baseline-webrtc` row found a g2g bug:
```
whepsrc location=http://127.0.0.1:18889/baseline/whep ! h264parse ! avdec_h264 ! fakesink
```
It was up in 7 of 25 intervals with 11 restarts. The first run failed at
startup with `pipeline error in WebRtcWhepSrc0: Hardware(Other)`, in the same
second `baseline-rtsp` got its 404. Every later failed run ended with
`[h264] non-existing PPS 0 referenced` and `pipeline error in FfmpegVideoDec0:
Hardware(Other)`. `whepsrc` forwards the P-frames it receives before the first
IDR, so the decoder gets slices before any SPS and PPS and fails the pipeline.
The other g2g WebRTC receivers drop video until the first keyframe and
`whepsrc` does not. A run that joins the stream on an IDR decodes: the run that
started 19 minutes in decoded 30 fps (RSS 29 to 51 MB, 4.2 ms) to the end.

Frame checks: a 7 minute local run on 2026-10-19 with `g2g-launch` from g2g
a988298b plus M1610, three pipelines at a 10 s sample interval. A table was made
with the README command from a 4 s 720p30 clip. `srtsrc ! tsdemux ! h264parse !
avdec_h264 ! checksumsink name=video`, fed by a looped ffmpeg SRT push, and
`rtspsrc ! h264parse ! avdec_h264 ! checksumsink name=video` from a local
mediamtx matched every frame over about 90 and 45 loops of the clip, with no
skipped frame and no timestamp jump. A file A/V row paced by `clocksync` on each branch
reported audio 7 to 12 ms earlier than video. Swapping the SRT feed to a
different clip opened a `content` incident (240 frames not in the reference).
The canary was restarted with it open, and the incident closed on the first
sample after the right clip was back, once and under its original id. Decoding the clip through
`qtdemux` and through `tsdemux` gave the same digests.

The same run found a g2g limit. Demux fan-out on a network source fails
negotiation: `srtsrc ! tsdemux name=d d. ! h264parse ! ... d. ! aacparse !
avdec_aac ! ...` and the `rtspsrc name=s s.video_0 ... s.audio_0` form both end
in `AacParse -> FfmpegAudioDec: video/x-h264 ... CapsMismatch` before any data
arrives, whichever branch comes first. PORTING.md lists network demux fan-out
as file sources only. So no live A/V row can run yet.

Janus and LiveKit peer rows: a 36 minute run on hercules on 2026-10-29, the
image built from g2g e2c18741, with only the new rows in its config beside the
peers container on pasta. Both readers were alive at 30 fps in all 36 samples
and matched 64746 frames each against `moving-bar.txt`, with no mismatched or
skipped frame, no timestamp jump and no incident. CPU over the run, from `ps`
times: the publishers 0.6% to 0.9% of a core, since they replay the encoded
loop, the readers 1.6% to 1.8%, Janus 1.1% and `livekit-server` 1.1%, all flat.
After a `SIGKILL` of either server, its rows restarted and closed their
incidents within 5 s. `livekit-server` ignores `SIGTERM` while a room has
participants. A reader that joins before its publisher exits on Janus's error
428 (No such feed), which `janusvrsrc` reports as `Hardware(Other)`.

### 18. Mutation testing (cargo-mutants)
The other techniques look for bugs in g2g. This one checks the g2g test suite
instead. cargo-mutants injects one bug at a time into g2g's source (a function
body replaced by a default value, an operator swapped, a match arm or a `!`
deleted), rebuilds, and runs the tests. A mutant the tests fail on is caught. A
mutant they pass is missed: no test pins down that behavior. g2g-core runs
against its in-crate suite with every feature that compiles code in (a mutant
in cfg'd-out code would count as missed). The g2g-plugins parsers the fuzz
targets cover run one file at a time against the module's unit tests plus the
integration tests that use the module directly.
```
tools/mutants-g2g.sh g2g-core -p g2g-core \
    --features std,multi-thread,runtime,metadata,dyn-slot,tracing -- --lib --tests
tools/mutants-g2g.sh g2g-plugins-mpegts -p g2g-plugins -f g2g-plugins/src/mpegts.rs \
    --features std,metadata,mp4-cenc -E fuzz_parse \
    --cargo-arg=--lib --cargo-arg=--test=m108_mpegts ...
```
Per-scope lists, commands and wall times are in `mutants/README.md`.
Result: g2g-core scored 59% (1114 mutants, 516 caught, 351 missed). g2g M1530
and M1531 added tests for 245 of the missed ones, and the other 106 are not gaps.
18 g2g-plugins parser files scored 79% (4886 mutants, 3365 caught, 882 missed,
59 timeouts, 580 unviable) against g2g 439f4e3. h265parse.rs (26%) and
h264parse.rs (52%) are the weakest. The missed plugin mutants have no tests yet.

### 19. Timestamp differential (fate-suite + gst-medias)
`calliope sweep --mode timestamps` runs every technique-15 stream through the
same g2g and GStreamer decode pipelines with `checksumsink hash=md5` in place
of `filesink`, and through `ffprobe -show_frames` for the first stream of that
kind. Each checksumsink line is one output buffer with its pts.
```
calliope sweep --mode timestamps --corpus corpus/fate-suite.toml --workdir runs/timestamps \
  --title "fate-suite timestamps" --report runs/fate-suite-timestamps.json
```
Method. The reference is ffprobe's `best_effort_timestamp`, the pts ffmpeg
stamps on each decoded frame. ffprobe lists frames in decoder output order,
which is the order g2g outputs them, so frames pair by index. `pkt_dts` is in
decode order and is not used. Where ffmpeg replaced a frame's own pts (the
packet had none, or the decoder's pts was out of order), g2g may also match
that pts unchanged. A g2g pts matches when it rounds to the same tick of the
stream time base, so the tolerance is half a tick. Both sides describe the
same integer container timestamp and g2g's conversion to nanoseconds
truncates by under 1 ns, so a larger gap is a different timestamp. The most
common g2g minus ffprobe difference over the paired frames is taken off
before comparing, so a stream shifted as a whole reports one offset. Audio
compares frame by frame too: a decoder outputs one frame per coded packet, as
ffprobe counts them. PCM is the exception, its frames are whatever chunk the
demuxer reads, so only the first frame pairs and the rest must increase. When
ffprobe has no timestamp at all, g2g's pts must increase. When GStreamer
stamps every frame as g2g does, the row is filed as a reference quirk.

Duration is not compared. g2g frames carry `duration_ns`, but no g2g output
prints it: checksumsink prints the pts only, as GStreamer's does. Comparing
it needs GStreamer's per-buffer `last-message` from `fakesink silent=false`
(or `identity silent=false`) under `g2g-launch -v`, which in gst-launch reads
`chain ... (N bytes, dts: ..., pts: ..., duration: ...)`.

Volume: fate-suite 2411 streams, gst-medias 284, against g2g master 133b1931
built as in technique 15. Result: fate-suite 865 streams agree (24 of them
where ffprobe has no timestamps and g2g's increase), 885 are unsupported and
27 decode to nothing, as in the decode sweep. Of the other 634, 523 are g2g
bugs (below), 46 are known differences, 60 are reference quirks, 2 are
harness limits, 1 is an unsupported container and 2 are open. gst-medias: 214
agree, 35 unsupported, 8 decode to nothing, 10 g2g bugs, 12 known differences
and 5 reference quirks.

Known differences: g2g keeps an MP4 edit list as the segment start and
leaves the buffer pts in media time, as GStreamer does, where ffmpeg shifts
every pts (45 fate-suite, 7 gst-medias, a constant offset per stream). g2g
stamps Matroska and FLV audio from the sample count, within the 1 ms tick
the container rounds to (1 and 5).

Reference quirks: GStreamer stamps the frames as g2g does in 44 (Vorbis in
Ogg by granule, MACE in MOV, ...). ffmpeg decodes the truncated last audio
frame (7, technique 15), decodes no frames (4), guesses AVI B-frame times
from the dts, drops overlapping fragments, and stamps the Vorbis preroll and
chained Ogg links differently. Harness limits: an MP4 sample holding several
MP3 frames that ffmpeg splits, and concatenated PNGs with no rate. Open:
`h264/attachment631-small.mp4` (decode errors, g2g 16.7 ms early where
GStreamer matches ffmpeg) and `filter/cropdetect.mp4` audio (an edit cutting
into the first AAC frame).

Open g2g bugs found here:
- **Frames without a pts carry pts 0.** FileSrc chunks carry pts 0, and every
  frame of a raw H.264, H.265, MPEG-2 or MPEG-4 elementary stream comes out at
  0 (431 fate-suite streams, 1 gst-medias). GStreamer interpolates from the
  VUI frame rate or leaves the pts unset.
- **WavParse stamps every buffer pts 0** (21 streams, PCM and the tagged
  codecs in WAV).
- **The encoder delay is not trimmed.** MP3 LAME headers and AAC iTunSMPB
  (29 streams): g2g emits the priming samples, ffmpeg and GStreamer drop them.
- **AviDemux drops empty chunks**, so every frame after a skipped one is
  stamped early (9 streams).
- **Opus pts ignore the pre-skip** in Matroska, WebM and Ogg (8 + 4 streams):
  the second frame is at 20 ms where ffmpeg and GStreamer put it at 13.5 ms.
- **MPEG-PS/TS frames without their own PES pts take an earlier pts**, so
  time goes backwards (8 streams, audio and video).
- **Tagged-codec AVI video comes out at pts 0** (zmbv, kgv1, 4 streams).
- **WebM Vorbis frames are stamped one block behind** the container (4).
- **The last ADTS frame after an ID3v2 tag is dropped** (2).
- **Reordered H.264 in MP4 comes out with pts going backwards**
  (`h264/late-sei.mp4`, `h264/mixed-nal-coding.mp4`), and so does
  `mpeg4/packed_bframes.avi`.
- **qdraw in MOV decodes 2 of 12 frames** (`quickdraw/Airplane.mov`).
- **`hevc/two_first_slice.mp4` gives one extra frame** repeating a pts.
- **audioresample at an identity rate emits one more buffer** at end of
  stream with the last pts (`aac/al_sbr_sr_48_2_fsaac48.mp4`).
- **g2g-launch prints checksumsink lines at most 64 per 100 ms** (a 64-deep
  bus drained every 100 ms, and checksumsink waits on a full bus), so a long
  stream times out: 1 fate-suite and 5 gst-medias streams.

### 20. Chunk-size invariance (fate-suite + gst-medias)
`calliope sweep --mode chunk-size` decodes every technique-15 stream on g2g
three times, with `filesrc blocksize=` 65536 (g2g's default and the
baseline), 4096 and 188, and requires the same outcome and the same MD5 of
the whole decoded output, raw video or PCM. The whole-output hash covers
every stream, packed pixel formats and resolution changes included, where
per-frame hashing at one geometry cannot.
```
calliope sweep --mode chunk-size --corpus corpus/fate-suite.toml --workdir runs/chunk-size \
  --title "fate-suite chunk-size" --report runs/fate-suite-chunk-size.json
```
Volume: fate-suite 2411 streams and gst-medias 284, three decodes each,
against g2g master 133b1931. Result: fate-suite 1495 streams decode
identically at all three sizes, 885 are unsupported and 27 decode at no size
(the same streams the decode sweep finds no output for, attached pictures and
streams ffmpeg rejects too). 4 differ: two are g2g bugs (`aac/id3v1.aac`,
`xma2/xma2-multistream-tail.xma`, below) and two are decodes that differ run
to run at one block size (`h264-conformance/FM1_FT_E.264` and
`mov/empty_edit_5s.mp4`, both full of decode errors that libavcodec's
threaded concealment resolves differently each run, ffmpeg's own decode
included). gst-medias: 240 identical, 35 unsupported, 8 no output at any
size, and 1 g2g bug (`mpegts/GH1_00094_1920x1280.MTS`, below). A first run
with 10 jobs filled the disk on a 4 GB raw dump, so gst-medias runs with
`--jobs 4`.

Open g2g bugs found here:
- **AacParse finds no frame when ADTS sync follows junk across a chunk
  boundary.** `aac/id3v1.aac` has 253 bytes of junk before the first sync.
  Below 300-byte chunks g2g decodes nothing (exit 0), from 300 up all 5
  frames. GStreamer decodes 5 at 188.
- **WavParse cuts a tagged codec's payload at the input chunk.** XMA2's
  `block_align` is 6 but its packets are 2048 bytes, so the decoder gets split
  packets: 512 bytes of PCM at blocksize 188, 18952 at 4096, 30720 at 65536.
- **TsDemux drops PES packets of a 192-byte M2TS stream fed in 188-byte
  chunks.** `GH1_00094_1920x1280.MTS` gives 165 video PES at blocksize 65536
  and 156 at 188. The other 156 are byte-identical.

### 21. Per-track differential (fate-suite + gst-medias)
`calliope sweep --mode tracks` lists every stream of every corpus file with
ffprobe and, for a file with more than one video or more than one audio
stream, decodes each of them by index on g2g (`decodebin current-video=N` /
`current-audio=N`) and on ffmpeg (`-map 0:v:N` / `-map 0:a:N`). Each track then
gets technique 15's per-frame or whole-stream differential. PCM tracks are
compared with ffmpeg too, since PCM converts exactly. Tracks of codecs that are
not bit-exact across decoders (AAC, ADPCM variants, packed pixel formats) are
only rerun for determinism, so for them the mode checks that each index
decodes, not which track it picks.
```
calliope sweep --mode tracks --corpus corpus/fate-suite.toml --workdir runs/tracks \
  --title "fate-suite tracks" --report runs/fate-suite-tracks.json
```
Volume: fate-suite 124 tracks in 35 files, gst-medias 31 tracks in 8 files,
against g2g master 027dcf4a. Result: fate-suite 20 tracks agree (6 of them
determinism only) and 91 are unsupported (MXF, IAMF, WTV, 4XM and HEIF
image items, which g2g cannot count streams in, and FLV sound format 9). Of
the other 13: 7 AC-3 and MP2 tracks in TS are a prefix of ffmpeg's
decode, short by the truncated last frames ffmpeg decodes (technique 15), 2
are `mov/dovi-p7.mp4` (ffmpeg drops a frame with a repeated timestamp,
technique 15), 2 are cover pictures ffprobe lists as video streams, and 2 are
streams ffprobe counts and g2g does not list (the Dolby Vision enhancement
layer of `mpegts/dovi-p7.ts`, the PIDs a PMT change adds in
`mpegts/pmtchange.ts`). gst-medias: 10 agree (4 determinism only), 20
unsupported, and `mpegps/sample_mpeg_program_stream_scr.mpg`, where ffprobe
counts two MP2 streams and g2g one. Every PCM track of
`mp4/multi_audio_5tones.mov` is bit-exact with ffmpeg's.

### 22. Seek differential (fate-suite + gst-medias)
`calliope sweep --mode seek --agreeing <decode report>` takes the planar video
streams where the decode sweep (technique 15, rerun at the same g2g) found g2g
decoding as ffmpeg does, reads their keyframes with `ffprobe -skip_frame
nokey`, and seeks to up to three keyframes after the first, spread evenly. The
target is the keyframe's time from the file's start time, rounded down to the
microsecond, so it lands on that keyframe whatever a demuxer's snapping. g2g
runs `g2g-launch --seek T` into checksumsink, ffmpeg `-ss T -copyts` into
framemd5, and the first 5 frames must be the same. Each keyframe target also
gets a non-keyframe target: the frame midway, in presentation order, between
that keyframe and the next, read from `ffprobe -show_entries packet=pts,flags`
without decoding and rounded down the same way. Audio streams of the bit-exact
codecs (technique 13) that the decode sweep agrees on get up to three targets
at a quarter, half and three quarters of their packets, each halfway through a
packet so the seek has to trim samples. ffmpeg decodes 1 s from `-ss T -copyts
-t 1 -i` (an output `-t` under `-copyts` ends at that timestamp instead), g2g
decodes from `--seek T` to PCM, and g2g's PCM must start with ffmpeg's. The
scenario id names the kind of target: `seek-key-T`, `seek-inter-T` or
`seek-in-packet-T`.
```
calliope sweep --mode seek --agreeing runs/fate-suite.json --corpus corpus/fate-suite.toml \
  --workdir runs/seek --title "fate-suite seek" --report runs/fate-suite-seek.json
```
Volume: fate-suite 195 targets on 92 streams, gst-medias 126 targets on 48
streams, against g2g master e2c18741. Result: fate-suite 125 agree, 65 are
inputs g2g cannot seek (AVI, IVF, MPEG-PS and elementary streams), 1 is a g2g
bug (below), and 4 are reference quirks: `flv/Enigma_Principles_of_Lust-part.flv`
carries out-of-order pts that ffmpeg trims by (2 targets), in
`flv/multitrack.flv` ffmpeg decodes no frame after the seek to 0.021, and
`h264/H264_might_overflow.mkv` has no DTS on any packet, so ffprobe gives it
no start time and `ffmpeg -ss` counts from 0. g2g counts from its first pts,
1.086, gst from 1.003, so `--seek 1.086` is past the end of the 1.25 s file.
gst-medias: 123 agree and 3 unsupported (AVI).

Open g2g bugs found here:
- **An FLV seek in `flv/multitrack.flv` lands a frame past the keyframe.**
  `g2g-launch --seek 1.064 filesrc location=fate-suite/flv/multitrack.flv !
  decodebin ! ...` starts at pts 1.167, `ffmpeg -ss 1.064` at the keyframe at
  1.126. The file's AAC starts at 62 ms and its video at 83 ms, and 1.064 s
  from the video's start is 1.147.

Non-keyframe and audio targets, against g2g master e2c18741: fate-suite 195
keyframe, 130 non-keyframe and 101 audio targets on 92 video and 34 audio
streams, gst-medias 126, 117 and 30 on 48 video and 10 audio streams. The
keyframe targets classify exactly as a plain rerun of this mode at the same
g2g. Non-keyframe, fate-suite: 84 agree, 20 unsupported (IVF, VOB, AVI, VP7,
an elementary stream), 3 g2g bugs (below), 1 past the end of
`h264/H264_might_overflow.mkv` (above), and 22 where ffmpeg misses the
target frame and g2g lands on it: on MPEG-TS `ffmpeg -ss` to a frame between
keyframes starts at the next keyframe, or decodes nothing when none follows (7
targets), in `mov/elst_ends_betn_b_and_i.mp4` and
`mov/mov_ibi_elst_starts_b.mov` it skips the frame exactly at the target, which
`-ss` 1 ms earlier gives (6), in `mov/test_iibbibb*.mp4` it skips the B-frames
shown before the I-frame it seeks to (4), `flv/Enigma_Principles_of_Lust-part.flv` carries
out-of-order pts (2) and ffmpeg's VP8 decoder fails after the seek in
`vp8/dash_video3.webm` (3). gst-medias: 42 agree and 75 MPEG-TS targets where
ffmpeg starts at the next keyframe (bipbop, `mpegts/tron_en_ge_aac_h264.ts`),
with g2g on the target frame in every one. Audio, fate-suite: 51 agree, 26
unsupported (raw FLAC and AC-3, MPEG-PS: g2g cannot seek them) and 24
diverge, gst-medias: 5 agree, 6 unsupported and 19 diverge. Of the 43
divergences 39 are g2g bugs (below). In `mpeg2/xdcam8mp2-1s_small.ts` (MP2,
2 targets) both engines start on the target sample and differ by 1 LSB from
each other and from a continuous decode, in `mpegts/GH1_00094_1920x1280.MTS`
(AC-3) ffmpeg starts at the next packet and g2g on the target sample, and in
the chained `ogg-flac/chained-meta.ogg` ffmpeg stops after 2106 sample frames,
which leaves it unresolved.

Open g2g bugs found by the non-keyframe and audio targets:
- **A Matroska or FLV seek between keyframes lands a frame late**, and on the
  last frame finds no frame at all (3 targets).
  `g2g-launch --seek 2.5 filesrc location=fate-suite/mkv/test7_cut.mkv ! decodebin !
  videoconvert ! video/x-raw,format=I420 ! checksumsink hash=md5` starts at pts
  2.542, its full decode has a frame at 2.500 and `ffmpeg -ss 2.5` starts there.
- **An Opus seek starts at the packet holding the target and decodes it with
  no pre-roll**, so it starts up to a packet early and up to its first 400 ms
  differ from a continuous decode (27 targets in Ogg, Matroska and TS, the 48
  agreeing Opus targets are mostly the Matroska test vectors).
  `g2g-launch --seek 0.202583 filesrc location=fate-suite/ogg/intro-partial.opus !
  decodebin ! audioconvert dithering=none ! audioresample !
  audio/x-raw,format=S16LE,rate=48000,channels=2 ! filesink location=out.pcm`
  starts at sample 9600, 124 before the target, and differs from a continuous
  decode for its first 238 ms, `ffmpeg -ss 0.202583` matches the continuous
  decode from the target sample 9724.
- **A FLAC seek in Matroska with a cover picture lands seconds late** (6
  targets). `--seek 1.0` on `gst-medias/defaults/matroska/flac_jpeg.0.mkv`
  (same audio pipeline, `rate=44100,channels=1`) starts at 1.940 s of the
  continuous decode, `--seek 2.559` at 5.067 s, and the targets at 5.1 s and
  7.6 s of the 10 s file report past the end.
- **A seek in `mkv/flac_channel_layouts.mka` loses the last 12288 sample
  frames** and reports the targets at 0.55 s and 0.81 s of its 1 s past the
  end (3 targets). `--seek 0.298657` with `rate=48000,channels=6` decodes 21504
  sample frames, ffmpeg 33791 to the end.
- **An Opus seek in `matroska/timed_frames_audio_video_1fps.mkv` ends after
  448 sample frames** at every target (3 targets). `--seek 5.003` on the 20 s
  file with `rate=48000,channels=1` writes 896 bytes and exits 0.

### 23. Remux round-trip (fate-suite + gst-medias)
`calliope sweep --mode remux --agreeing <decode report>` copies each file whose
streams the decode sweep agrees on into mp4, mkv, ts and flv with
`filesrc ! parsebin name=p p.video_0 ! queue ! m. p.audio_0 ! queue ! m. <mux> name=m !
filesink`, one branch for each of the file's first video and audio streams,
and decodes the copy with g2g. Each stream's decode of the copy must hold its
decode of the original in order: every frame digest (checksumsink, so no raw
video reaches the disk) or every PCM sample frame. Priming samples and
frames an MP4 edit list cuts come back in a container without one, as with
`ffmpeg -c copy`, and count as agreeing. A muxer refusing a codec is
unsupported.
```
calliope sweep --mode remux --agreeing runs/fate-suite.json --corpus corpus/fate-suite.toml \
  --workdir runs/remux --title "fate-suite remux" --report runs/fate-suite-remux.json
```
Volume: fate-suite 1452 streams in 1390 files and gst-medias 234 streams in
184 files, four containers each, against g2g master 027dcf4a. Result
(stream and container pairs): fate-suite 757 agree (153 with priming or
edit-cut units back), 2728 are elementary streams parsebin cannot fan out,
2011 have a codec the muxer does not take, 4 are inputs g2g does not decode,
8 decode to no frames at all, 4 are `mov/mov-2elist-elist1-ends-bframe.mov`
(two edits, the copy keeps the media between them), and 296 are g2g bugs.
gst-medias: 259 agree, 420 elementary streams, 224 refused codecs, 33 g2g
bugs.

Muxer coverage, unsupported here but taken by the GStreamer muxer of the same
name: mp4mux and matroskamux take the same codecs at any pad count (H.264,
H.265, VP8, VP9, AV1, AAC, Opus and text). mp4mux refuses MP3, AC-3, ALAC and
MPEG-4 Part 2 video. matroskamux refuses Vorbis, FLAC, PCM, MP3, Theora,
MPEG-2, MJPEG and ProRes. mpegtsmux refuses MPEG-2 video and MP3. flvmux
refuses Opus, MP3 from MPEG-PS and VP6. flvmux, mp4mux and matroskamux also
refuse LOAS/LATM AAC, and mpegtsmux refuses USAC. A refusing muxer logs its
name and the caps it cannot carry.

Open g2g bugs found here:
- **parsebin cannot fan out files decodebin plays** (280 pairs, 70 streams):
  WAV, IVF, Ogg Theora and VP8, FLV VP6 and H.264, and AVI with a tagged codec
  fail with `no caps overlap between FileSrc and demux` or `no free output pad
  named 'video_0'`.
Rechecked at g2g master 1a3bdfcc, the remux keeps every frame and sample of
the bipbop TS AAC through mp4mux, `mpegts/tron_en_ge_aac_h264.ts` AAC through
flvmux, matroskamux and mp4mux, `mkv/test7_cut.mkv` through mp4mux,
`aac/al04sf_48.mp4` through mpegtsmux and `webm/opus_vp9-alpha.webm` Opus
through mp4mux. Bugs 75-81 cover the rest of the pairs this sweep found.

### 24. CoT differential (jmisb KlvToCot)
`calliope cot-diff` builds one ST 0601 local set per case in
`scenarios/cot-jmisb-diff.toml` with jmisb's encoder, then converts the packets
to CoT twice: jmisb 1.12.0 `KlvToCot` (the ST 0805 reference) and g2g
`filesrc caps=meta/x-klv ! cotsink spi=true`, whose datagrams are caught on a
loopback UDP socket. Both engines' XML is flattened by the same Java DOM code
into `element/path@attribute` values and paired by case (the tag 2 time the
harness assigns) and event kind (platform track or SPI). Numbers compare
within g2g's printed precision, and one tag 15 step for `hae`. Every intended
difference has an `[[allow]]` entry with its reason, and an entry no
difference uses fails the run. Both engines get the scenario's `uid`, jmisb
through its platform uid override, since jmisb otherwise derives
`<designation>_<mission>`.

g2g converts an MSL height (tags 15, 42, 25) to HAE with the EGM96 geoid,
jmisb passes MSL through. That `hae` difference is allowed only where g2g
minus jmisb equals jmisb's own bicubic EGM96 geoid height
(`org.jmisb.elevation.geoid.Geoid`, unreleased, built by `fetch.sh` from a
pinned commit) within 1 m. Cases at the geoid low south of India, the high
over New Guinea, the Andes, the dateline and both poles exercise the grid.
```
eval "$(tools/jmisb/fetch.sh)"     # jars into ~/.cache/calliope/jmisb, sha1/sha256-checked
CALLIOPE_G2G_LAUNCH=<g2g-launch built with udp-egress> calliope cot-diff --report runs/cot-diff.json
```
Volume: 25 cases (MSL-only, tag 75, tag 104, tag 78, target with and without
CE90/LE90, frame-center fallback, uid fallbacks, azimuth wrap, missing time
or position, seven geoid locations). Result at g2g master 1dea31c6: pass, no
unallowed difference. The largest geoid offset error is 0.94 m (New Guinea
SPI target and the Indian Ocean low), from g2g's 1 degree grid against
jmisb's bicubic 15 minute one.

Found and fixed in g2g: the platform event uid and the SPI `p-p` link uid
disagreed when tags 10 and 3 were present, so the SPI linked to a track that
did not exist, and the sensor cone had no `model` (tag 11).

## Bugs found

Bugs 1-3 were found by coverage-guided fuzzing (technique 8), bug 4 by the audio
decode differential (technique 13), bugs 5-6 by the interlace / audio surface
added 2026-08 (techniques 1 and 13), bugs 7-28 by the corpus sweep at 42c0a809
bugs 29-32 and 33-36 by its re-sweeps (technique 15), bug 37 by building the
sweep binary on Fedora 44, bugs 38-57 by the corpus sweep at b84a510a, bug 58
by the canary (technique 17), bugs 59-62 by the sweep at 6c675bef, bug 63
by the sweep at a988298b, bugs 64-67 by the sweep at 6e1fa495, bugs 68-71, 73 and 74
by golden conformance through nvdec (technique 2, the nightly GPU gate) and bug 72
by golden conformance through VulkanVideoDec on RADV, and bugs 75-81 by the
remux round trip (technique 23). All are fixed in g2g with regression tests.

1. **FLV demuxer out-of-bounds panic.** `flv.rs::parse_tag` indexed the AVC
   composition-time bytes directly while guarding the rest; a video tag shorter
   than 5 bytes panicked. DoS on truncated FLV.
2. **ST 2110-7 dedup remote DoS.** `st2110dup::accept` looped ~2^64 times when a
   backward-wrapping RTP sequence number (e.g. 65535 after 0) resolved above the
   window head. A 32-byte packet pair wedged the receiver. Fixed by bounding the
   window advance and resolving the wrap by signed delta.
3. **HEVC SPS short-term-RPS integer overflow.** `h265parse::parse_h265_short_term_rps`
   accumulated Exp-Golomb POC deltas (`delta_poc_sX_minus1`, `ue(v)` up to
   `u32::MAX`) in unchecked `i32`; a malformed SPS overflowed the running POC. It
   bounded the picture *counts* (> 16) but not the per-delta values. Panics under
   overflow-checks (a hardened / debug-build DoS on attacker input), silent wrap
   otherwise. Fixed with checked arithmetic that rejects the malformed SPS.
4. **Opus pre-skip / end-trim not applied.** g2g's Opus decode emits every
   decoded sample instead of trimming the OpusHead pre-skip and the granule-
   position end padding. A 1s mono 48k clip decodes to 48960 samples (312
   pre-skip + 48000 + 648 end pad) where ffmpeg/gstreamer via libopus emit
   exactly 48000; the retained samples are otherwise bit-exact (g2g[312:48312]
   matches the reference). Not a memory-safety bug, a correctness / A-V-sync one:
   every decoded stream was shifted and over-long. Fixed in g2g M750 (the demuxer
   forwards `OpusHead` in-band and marks the end-trim via the final granule
   position; the decoder drops the pre-skip window), with the adjacent M751
   fixing a one-sample loss in the identity `audioresample` path the same
   differential exposed.
5. **decodebin on MPEG-TS ignored the PMT's video codec.** The `decodebin`
   primary-stream sniff declined to select a stream whenever the transport
   stream carried any video track, assuming `TsDemux`'s default H.264 port was
   right; an MPEG-2 (or H.265) video TS then negotiated an H.264 decoder and the
   pipeline failed `NotConfigured` before decoding a frame. Found by the
   mpeg2-ts-interlaced differential (g2g produced 0 bytes). Fixed in g2g M936:
   the sniff now returns the PMT's first video stream with an explicit
   `stream=<codec>` selection.
6. **Float->s16 audio conversion off by 1 LSB from every other engine.** g2g's
   libavcodec audio decode converted float samples with truncation at 32767
   scale where ffmpeg (swresample) and GStreamer round to nearest at 32768
   scale, so any float-codec decode (AC-3, AAC) differed from ffmpeg's decode of
   the same stream on ~75% of samples, a permanent quantization bias. Found by
   the ac3 differential. Fixed in g2g M937 (swresample-matching round-to-even).
7. **decodebin decoded the wrong stream.** `decodebin ! audioconvert` on a file
   with audio and video built the video chain (M1490).
8. **Demuxers dropped streams they did not map** and leaked the default H.264
   port, so audio-only MP4 and WebM files got a video decoder (M1492, M1495).
9. **Typefind took non-H.264 data for H.264,** including ID3-tagged ADTS and
   MXF (M1494).
10. **Mp4Demux failed CapsMismatch** on fragmented, truncated and version 1
    files and on a video track behind an audio track (M1500).
11. **Edit lists were ignored,** so frames the edit cuts were emitted (M1548,
    M1553).
12. **Mp4Demux used only the first sample description** (M1501).
13. **MP4 AAC with a program config element decoded to nothing** and g2g-launch
    exited 0 (M1502).
14. **ER AAC, AAC-ELD and USAC failed decoder setup** (M1549).
15. **WavParse failed on extra RIFF chunks** and decoded the bytes after the
    `data` chunk (M1510).
16. **MkvDemux merged two audio tracks into one stream** (M1511).
17. **A Matroska file cut inside a Cluster lost frames** (M1543).
18. **Field-coded MPEG-2 in TS decoded wrong** because no parser reassembled
    pictures split across PES packets (M1544).
19. **PsDemux stopped after the first frame** of `mpeg2/t.mpg` (M1545).
20. **VP6, VP6A and other FLV, TS and IV8 streams failed NotConfigured** (M1546,
    M1550, M1551, M1552).
21. **FfmpegVideoDec failed the stream on an access unit libavcodec rejects**
    (M1542).
22. **NalParse failed on a raw H.264 file with bytes before its first start
    code** (M1541).
23. **JPEG with padding between images failed in the parser** (M1540).
24. **Multichannel Opus failed in OpusDec** (M1512).
25. **FlacParse split frames wrong** (M1513).
26. **OggDemux plugged OpusDec for any Ogg file with a video stream** (M1491).
27. **Unsupported codecs failed with a caps error** instead of naming the
    missing decoder, when a demuxer drops the stream (M1492).
28. **decodebin had no chain for PCM U8 in AVI** (M1493).
29. **Version 0 `ctts` and `trun` offsets were read unsigned,** so the segment
    clip dropped every other frame of three MOV files (M1558).
30. **TsDemux forwarded every PID of a codec on one port** (M1559).
31. **TS and PS opened the segment at the first PTS,** which cut open-GOP B
    frames ahead of the first I frame (M1560).
32. **AC-3, AAC and MP3 parsers lost the demuxer time** when frames arrived one
    per chunk, so the segment clip dropped TS audio (M1561).
33. **VP6-alpha had no raw format with alpha** (M1554).
34. **h265parse output the leading RASL pictures** of a CRA that starts the
    stream (M1555).
35. **The MP4, Matroska and FLV muxers wrote ER AAC, ELD and USAC wrong**
    (M1556).
36. **Audio decoders kept the AAC and USAC priming** that the edit list cuts
    (M1557).
37. **The `vpx` feature failed to build** against libvpx 1.15 and libclang 22
    (M1547).
38. **Matroska AAC decoded to silence** (M1562).
39. **Mp4Demux failed CapsMismatch on AAC** with a program config element, a
    sync extension or implicit SBR (M1563).
40. **AviDemux rejected an AVI cut short** by the end of the file (M1564).
41. **PsDemux merged two MP2 streams into one** (M1565).
42. **TsDemux sent DVB AC-3 to MpegAudioParse** (M1566).
43. **The mp4 demuxers had no mapping for QuickTime PCM or MP3** (M1567).
44. **Matroska PCM, Ogg VP8 and Ogg Theora were mapped wrong** (M1568).
45. **decodebin had no chain for mu-law and A-law in AVI** (M1569).
46. **MjpegDec failed on a frame without Huffman tables** (M1570).
47. **AviDemux overflowed the stack on nested `rec ` lists** (M1571).
48. **FlvDemux took some length-prefixed H.264 NALs for Annex-B** (M1572).
49. **Multi-entry edit lists were not applied** (M1573).
50. **The audio edit end was not applied** (M1574).
51. **Only the first link of a chained Ogg FLAC file decoded** (M1575).
52. **A damaged Matroska Cluster was not skipped** (M1576).
53. **Unsupported codecs were not named at launch** (M1577).
54. **USAC end of stream failed with Hardware(Other)** (M1578).
55. **Interlaced AVI motion JPEG came out as half-height fields** (M1580).
56. **AviDemux ignored the `avcC` H.264 framing** (M1581).
57. **A truncated MOV PCM track was refused** (M1582).
58. **whepsrc passed P-frames ahead of the first keyframe** (M1523).
59. **Typefind missed MPEG-1/2 video elementary streams** (M1583).
60. **Typefind missed elementary streams that do not start at byte 0** (M1584).
61. **AviDemux did not map `VP60` and the mp4 demuxers did not map `AVDJ`** (M1585).
62. **aacparse dropped the last ADTS frame of a file ending in an ID3v1 tag** (M1586).
63. **ffmpegdec failed a tagged stream on the cut last chunk libavcodec rejects** (M1615).
64. **MjpegDec failed RGB-coded JPEGs** (M1793).
65. **MjpegDec failed JPEGs zune-jpeg rejects (12-bit, sampling factor 3)** (M1794).
66. **A tagged codec's 4:2:2 or 4:4:4 output was refused as I420** (M1796).
67. **videocrop failed RGB, P010 and alpha frames under a clean aperture** (M1797).
68. **nvdec decoded 12-bit, mixed-depth, SP/SI-slice and tiles-with-WPP streams wrong without an error** (M1798).
69. **nvdec output the pictures waiting at a CRA that follows an end of sequence** (M1799).
70. **nvdec scaled odd-size pictures to the next even size** (M1801).
71. **nvdec decoded a VP9 inter frame bigger than the decoder with no reference frames** (M1801).
72. **VulkanVideoDec repeated earlier pictures on RADV when an H.264 frame_num gap was not passed to the driver** (M1805).
73. **nvdec failed a VP9 show_existing_frame of a frame still held downstream** (M1811).
74. **nvdec failed a VP9 superframe of two hidden frames and a show_existing_frame, which NVIDIA's parser rejects when handed it whole** (M1813).
75. **flvmux, mp4mux and matroskamux dropped the program config element** of
    channel-configuration-0 AAC, so ffmpeg failed `aac/al04_44.mp4` out of
    flvmux (M1842).
76. **mpegtsmux took USAC** and wrote a file nothing decodes (M1843).
77. **LATM AAC lost samples** through flvmux and mpegtsmux: mpegtsmux carries it
    as it arrives and the other muxers refuse it (M1844).
78. **fMP4 fragments without a tfdt restarted their track at 0,** so
    `mp4/fragmented_nonseekable_sink.mp4` lost 3 of 300 frames through
    matroskamux and mpegtsmux (M1845).
79. **Opus out of MPEG-TS lost its channel count and OpusHead,** so 7.1 Opus in
    TS failed to remux into matroskamux and mpegtsmux (M1859).
80. **The mkv, flv, TS, PS and fragmented-MP4 demuxers clipped open-GOP B frames**
    presenting before the segment start, so `h264/twofields_packet.mp4` lost 2
    of 147 frames through matroskamux and mpegtsmux (M1883).
81. **matroskamux dropped an Opus end trim shorter than a millisecond,** so
    `webm/opus_vp9-alpha.webm` came back 8 stereo samples longer (M2204).

## Not a gap

- Muxers (mp4mux, matroskamux, mpegtsmux, flvmux) are covered by g2g's own tests
  (`m291_mp4mux` ffmpeg-validated, `m120_flvmux` roundtrip, `m294`/`m296`/`m114`/
  `m115`). Their input is trusted encoder output, not attacker-controlled, so
  they are low-yield for a differential / fuzz harness.
- The g2g-capi C ABI wrapper was read end to end: every `extern "C"` fn NUL-checks
  its handles via `ptr::as_ref` / `as_mut`, validates C strings as UTF-8, guards
  `data.is_null() && len != 0`, and returns error codes instead of panicking
  across the boundary. The pointer / lifetime discipline is caller-contract (a
  fuzzer passing garbage pointers only reproduces caller misuse), so the fuzzable
  surface it adds is the launch-string parser it forwards (`parse_launch`, fuzzed
  above). No wrapper-level gap found.
- Feature-gated parsers behind the HTTP stack (`mpd` / DASH via `roxmltree` +
  http-src, `onvif` via `reqwest`) are a poor fit for the in-process ASan
  libFuzzer rig (network runtime, huge build); fuzzing them needs a harness that
  extracts the pure parse fn or mocks the transport. Deferred, not covered.
- **Audio golden.** Opus / AAC decode is now differential + determinism
  (technique 13), but there is no golden audio oracle: RFC 6716 Opus conformance
  uses a tolerance compare (`opus_compare`), not a bit-exact `decoded-md5`, so no
  official audio vector maps onto the golden mode. Not covered.
