# Architecture

Platform crates own files, devices, allocation, tasks, clocks, and rendering.
Portable format, codec, and player crates do not depend on a platform. The
host can inspect an ISO and play an ISO or optical drive locally. In proxy
playback the ESP32-P4 owns DVD interpretation and decoding; the host supplies
drive I/O and A/V sinks.
A drive backend (`MmcTransport`) is independent of the output backend. The
standalone P4 path will use DSI and I2S; those sinks are not implemented.

`player-core` owns presentation types, audio-master timing, device contracts,
and bounded control state. `companion-protocol` encodes them on the USB link.
`playback` owns common DVD route checks, video output format decisions,
subpicture packet routing, DTS packet timing, and the local seek planner.
The host and P4 supply file reads, buffers, decoder storage, and output tasks.
The P4 uses PIE kernels through the portable MPEG-2 kernel traits. The host
uses scalar kernels. Both use the same MPEG-2 decoder.
The P4 engine owns route loading, decoder lifecycle, and cancellation. Its
`DriveBackend`, `ControlBackend`, and `OutputBackend` keep USB framing out of
DVD control. A chapter or track restart joins the old decoder and publishes a
new epoch after output configuration succeeds. Queued PCM is not played PCM;
the audio device’s consumed-sample clock controls video presentation. See
`docs/COMPANION.md`.

## Portable and platform boundaries

`ac3`, `mp2`, `cea608`, `companion-protocol`, `dvd-menu`, `dvd-ifo`, `dvd-lpcm`,
`media-io`, `mmc`, `mpeg-ps`, `mpeg2`, `player-core`, and `udf` compile without
`std`. `mpeg2` uses `alloc` for bounded data. `frame-pool` and platform crates
use `std`; ESP32-P4 runs `std` on ESP-IDF. Scalar codec kernels are the
reference. Platform SIMD/PIE code receives checked blocks or prediction plans;
unsafe and architecture code stay outside portable crates.

| Crate or platform | Owns |
| --- | --- |
| `mpeg2` | MPEG-2 video elementary-stream syntax and reconstruction |
| `ac3`, `mp2`, `dvd-lpcm` | bounded audio decoding; see `docs/AUDIO_FORMATS.md` |
| `udf`, `mpeg-ps` | UDF descriptors, PS/PES routing, PTS-to-picture binding; see `docs/DVD_NAVIGATION.md` |
| `dvd-ifo`, `dvd-menu`, `cea608` | IFO routes, menu/NAV/SPU commands, caption memories; see `docs/DVD_NAVIGATION.md` |
| `media-io`, `mmc` | block traits, CDB construction, probe and checked sector reads |
| `player-core` | presentation, output contracts, control, epochs, credits, clocks |
| `companion-protocol` | MMC and A/V wire codecs |
| `frame-pool` | cloneable, generation-checked PSRAM frame leases |
| `linux-scsi` | SG v3 and BSG v4 adapters with UAPI ioctls isolated |

The decoder requests a writable frame with `FrameStore::try_allocate`, then
freezes it into an immutable cloneable handle. Each `step` consumes an exact
input prefix and yields at most one event, `NeedInput`, or `NeedFrame`. Pool
exhaustion consumes no further input until a lease exists. The decoder keeps
at most two I/P anchors and one writable candidate. B pictures are never
references. Three slots cover decoder-owned work; queued pictures need more.
Storage is recycled after the decoder and presenter release it. Incomplete
input is streaming state. Syntax errors include an absolute byte/bit position.
Valid syntax outside the subset returns `DecodeError::Unsupported` without
pixels. The ESP build disables the `visible-hash` SHA-256 feature.

## MPEG-2 subset

| Area | Accepted |
| --- | --- |
| Stream | MPEG-2 Main Profile at Main Level, 4:2:0 elementary stream |
| Size | progressive or interlaced, at most 720x576 |
| Picture | I/P/B frames and legal I/I, I/P, P/P, B/B field pairs |
| DCT and quantizer | frame/field DCT; default or downloaded intra/non-intra matrices; linear or nonlinear scale |
| VLC and scan | default/alternate intra VLC; zigzag/alternate scan; intra DC precision 0–3 |
| Motion | forward/backward/bidirectional frame/field, 16x8 field, dual-prime, skips, syntax-only concealment vectors |
| Timing/output | legal field-order/repeat-first-field cadence; immutable planar 8-bit YUV420 frames |

GOP headers and user data are permitted. Sequence-display,
picture-display, copyright, and quant-matrix extensions are consumed and
reported. Camera-parameters and ITU-T extensions are bounded and skipped.
Reject MPEG-1 sequences, scalable profiles/extensions, reserved extension
IDs, 4:2:2, 4:4:4, oversized pictures, and damaged-stream concealment or
resynchronization. H.262 clause 8.1 MPEG-1 decoding is outside this subset.
For 4:2:0, a set `load_chroma_*_quantiser_matrix` flag is a syntax error.

A P picture needs the latest anchor before allocation. A B picture uses the
past/future pair, or the past anchor alone for a backward-only or intra
leading picture. B output is immediate; I/P output is delayed per H.262
6.1.1.11. Failure does not rotate anchors. An intra matrix download needs
DC weight 8 and nonzero weights. Downloads convert zigzag to raster and
persist until replaced or reset by a sequence header. A non-intra download
also applies to coded P residuals. Decoder equations and clause maps are in
`docs/MPEG2.md`.
