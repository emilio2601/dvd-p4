# Architecture

## From disc to display

To play a chapter, the navigator reads the title set’s IFO and selects its
cells for the active angle. Each cell names a range of sectors in the VOB
set, which can span files such as `VTS_01_1.VOB` and `VTS_01_2.VOB`. UDF
maps file offsets to 2,048-byte disc sectors. For an optical drive, the
host sends the starting LBA and block count in an MMC `READ (12)` command.
For an ISO, it reads the corresponding blocks from the file. [DVD navigation](DVD_NAVIGATION.md)

The VOB carries an MPEG program stream. The demuxer routes PES payloads
to the video, audio, and subpicture decoders. One MPEG-2 picture can span
several packets. The decoder reconstructs the Y, Cb, and Cr planes, keeps
the I/P references, and releases pictures in presentation order. The selected
audio track decodes to PCM. [Audio formats](AUDIO_FORMATS.md)

The host schedules pictures against the audio device’s played sample count.
Silent routes use a monotonic video clock. The renderer draws subtitles, menu
highlights, and captions at presentation. Subsequent P and B pictures can
still use the original pixels for prediction.

## What runs on the P4

In desktop playback the host runs the whole path. With `play --p4 usb`,
the P4 takes over navigation, UDF, demux, and decoding. It sends MMC read
requests over USB and receives sectors from the host. Decoded video, PCM,
and overlays travel back to the host for presentation. The host sends clock
updates and playback controls, and returns credits as its queues make room. [Companion protocol](COMPANION.md)

The P4 engine’s `DriveBackend`, `ControlBackend`, and `OutputBackend` traits
isolate USB framing. On restart, it joins the old decode task and configures
output before publishing the new epoch. Epoch IDs let the host discard
audio and video left over from before a seek.

## Code map

| Component | Responsibility |
| --- | --- |
| `media-io`, `mmc`, `css` | Block access, MMC commands, and [CSS authentication and sector descrambling](CSS.md) |
| `linux-scsi`, `macos-scsi` | Native drive transports for Linux SG/BSG and macOS IOKit |
| `udf`, `dvd-ifo`, `dvd-menu` | File extents, title and menu metadata, VM commands, NAV packs, and subpictures |
| `mpeg-ps`, `mpeg2`, `cea608` | PES routing and timestamps, video reconstruction, and closed-caption state |
| `ac3`, `mp2`, `dvd-lpcm`, `dts` | Audio frame parsing and decoding |
| `player-core`, `playback` | Presentation clocks, epochs, credits, route selection, overlays, and [seeking](SEEKING.md) |
| `frame-pool` | Reusable frame buffers with shared ownership, backed by PSRAM on the P4 |
| `companion-protocol` | Wire formats for MMC, audio, video, and controls |

The portable media and codec crates use `no_std`. The platforms own I/O,
tasks, clocks, and allocation. MPEG-2 uses bounded `alloc` and a platform
`FrameStore`. Its `try_allocate` method supplies writable pixels. Calling
`freeze` shares the completed frame. The pool must fit two I/P references, the current picture,
and queued output. The pool and platforms use `std`. Scalar kernels are
the reference for the P4’s PIE implementations.

## MPEG-2 subset

| Area | Accepted |
| --- | --- |
| Stream | MPEG-2 Main Profile at Main Level, 4:2:0, at most 720x576 |
| Picture | progressive/interlaced I/P/B frames; I/I, I/P, P/P, B/B field pairs |
| DCT and scale | frame/field DCT, default or downloaded matrices, linear/nonlinear scale |
| Codes | default/alternate intra VLC and scan; intra DC precision 0–3 |
| Motion | forward/backward/bidirectional frame/field, 16x8 field, dual-prime, skips, syntax-only concealment vectors |
| Output | legal field-order/repeat-first-field cadence, immutable planar 8-bit YUV420 |

Decode errors carry a stream position. Unsupported syntax returns
`DecodeError::Unsupported`. See [MPEG-2](MPEG2.md) for extension handling
and specification clauses.

## Planned P4 presentation

Today the host composites overlays and runs the [Linux kiosk](KIOSK.md).
The planned P4 compositor would draw subtitles, highlights, captions, and
kiosk UI into a separate output frame for USB or a future DSI display.
It would need embedded fonts and a way to redraw while paused or with the
drive empty. The host would still supply drive I/O, audio, timing, and input.
