# Architecture

## Dependency direction

Platform crates own files, SD cards, ESP-IDF services, allocation, display,
audio, and input. Format and codec crates do not depend on a platform crate.
The decoder consumes byte chunks. It does not open files or read sectors.

```text
platform/host ─┬─ companion-protocol ── mmc ── media-io
               ├─ player-core ── companion-protocol
               ├─ ac3, dvd-ifo, dvd-lpcm, mpeg-ps, mpeg2, udf, media-io
               ├─ linux-scsi ── mmc   (Linux only)
               └─ CPAL, Glium/Winit, serial2
platform/esp32p4 ─┬─ companion-protocol, mmc, media-io
                  ├─ udf, mpeg-ps, mpeg2, dvd-lpcm, player-core
                  └─ frame-pool ── mpeg2
```

The host uses USB CDC for the companion link (the kernel ACM tty, or the raw
CDC interfaces through `nusb`), BSG v4 for `/dev/bsg/*`, SG v3 for `/dev/sg*`
and `/dev/sr*`, USB Bulk-Only Transport through `nusb` for a drive selected
as `usb`, CPAL for audio, and a Winit/Glium EGL renderer. The SCSI worker, audio callback, and video loop run
independently. Companion playback disc interpretation runs on the ESP32-P4. The host
also has ISO metadata inspection, chapter-range decode, and local A/V playback
commands. Local playback uses a bounded decode worker, an audio device clock,
and fresh decoder state for each chapter jump. The host SCSI service and a
P4 USB-host driver are interchangeable `MmcTransport` backends.
See `docs/COMPANION.md`.

## `no_std` policy

`ac3`, `cea608`, `companion-protocol`, `dvd-menu`, `dvd-ifo`, `dvd-lpcm`, `media-io`, `mmc`, `mpeg-ps`, `mpeg2`,
`player-core`, and `udf` compile without `std`. `mpeg2` uses `alloc` for
bounded data. `frame-pool` and platform crates use `std`. ESP32-P4 runs `std`
on ESP-IDF.

## Crate boundaries

| Crate | Owns |
| --- | --- |
| `ac3` | AC-3 CRC and syntax checks, scalar native-channel PCM decoding; see `AC3.md` |
| `companion-protocol` | version-2 MMC and A/V framing and payload codecs |
| `media-io` | sequential, random-access, and block-device traits |
| `mmc` | `MmcTransport`, M0 proxy framing, read-only probe, bounded DVD-sector reads |
| `mpeg2` | MPEG-2 video ES syntax and reconstruction, subset below |
| `mpeg-ps` | bounded incremental PS/PES routing, PTS-to-picture binding |
| `cea608` | fixed CEA-608 caption memories and DVD GOP packet parsing |
| `dvd-menu` | bounded DVD command, NAV, and subpicture interpretation |
| `dvd-ifo` | borrowed IFO metadata and a constrained sequential chapter route |
| `dvd-lpcm` | DVD LPCM validation, PTS binding, 48 kHz stereo S16LE unpack |
| `udf` | validated UDF 1.02 descriptor and path reader |
| `frame-pool` | bounded cloneable frame recycling over `FrameBufferFactory` |
| `player-core` | audio-master timing, PTS unwrap/inference, epoch validation, receiver credits |
| `linux-scsi` | `MmcTransport` over BSG v4 and SG v3, UAPI ioctls isolated |

## Memory ownership

The decoder requests a writable frame through `FrameStore::try_allocate` and
freezes each completed frame into an immutable cloneable handle. The host
wraps the allocation in a shared owner. The ESP32-P4 uses generation-checked
reference-counted PSRAM leases from `frame-pool`. Each `step` consumes an
input prefix and yields at most one event, `NeedInput`, or `NeedFrame`. On
pool exhaustion a retry consumes no input until a lease exists. The platform
owns waiting, queueing, and cancellation.

The decoder retains at most two I/P anchors and one writable candidate. B
pictures are not retained. Storage is recycled after both the decoder and
the presenter release it. Three slots cover decoder-owned work. Queued
pictures need more. The `visible-hash` feature (SHA-256) is disabled in the
ESP package.

## Error model

Incomplete input is streaming state. Syntax errors carry an absolute byte/bit
position and context. Valid syntax outside the subset returns
`DecodeError::Unsupported` with a typed `UnsupportedError` and produces no
pixels. Limits bound dimensions, buffered unit size, frame memory.

## MPEG-2 subset

| Area | Accepted |
| --- | --- |
| Stream | MPEG-2 video elementary stream, Main Profile at Main Level, 4:2:0 |
| Sequence | progressive or interlaced, at most 720x576 |
| Picture | I, P, B frame, or legal I/I, I/P, P/P, B/B field pair |
| DCT | frame or field DCT in frame pictures |
| Quant matrices | MPEG-2 defaults or intra and non-intra downloads |
| Quantizer scale | linear or non-linear |
| Intra VLC, scan | default or alternate table, zigzag or alternate scan |
| Intra DC precision | 0 to 3 (8 to 11 bits) |
| Motion | forward, backward, bidirectional frame or field, field-picture 16x8, dual-prime, P/B skips, syntax-only concealment vectors |
| Timing | one output per progressive frame, legal field-order and repeat-first-field cadence |
| Output | owned immutable planar 8-bit YUV420 handles |

GOP headers and user data may be present. Sequence-display, picture-display,
copyright, and quant-matrix extensions are consumed and reported.
Camera-parameters and ITU-T extensions are bounded and skipped.

Rejected: MPEG-1 sequences, scalable extensions and profiles, reserved
extension identifiers, 4:2:2, 4:4:4, dimensions above limits, damaged-stream
concealment and resynchronization. H.262 clause 8.1 MPEG-1 decoding is
outside the project. In 4:2:0 `load_chroma_*_quantiser_matrix` is zero by
rule. A set flag is a syntax error.

Anchors: a P picture needs the latest anchor before allocation. A B picture
uses the past/future pair, or a past anchor alone for backward-only or intra
leading pictures. A completed B is emitted at once. I/P output is delayed per
H.262 clause 6.1.1.11. A failed candidate does not rotate anchors.

Matrices: an intra download needs DC weight 8 and non-zero weights. Downloads
are converted from zigzag to raster order and persist until the next download
or sequence header. A non-intra download applies to coded P residuals.
Syntax, field-pair, and reconstruction detail: `docs/MPEG2.md`.

Local disc navigation uses the menu IFO tables and the `dvd-menu` primitives.
The host resolves domain transitions to UDF files and cell routes. It owns
menu clocks, queues, pixel buffers, and input. Shared presentation geometry
maps DVD coordinates to the framebuffer and maps mouse input back to the DVD.
The P4 companion protocol has no menu input or overlay extension.
