# Architecture

Portable crates use `no_std`; platforms own I/O, allocation, tasks, clocks,
and rendering. Proxy playback uses P4 decoding and host drive/A/V I/O.
`MmcTransport` separates drive access from output.

| Component | Owns |
| --- | --- |
| `mpeg2` | video elementary-stream syntax, scalar reconstruction, frame events |
| `ac3`, `mp2`, `dvd-lpcm`, `dts` | bounded audio decoding; [format rules](AUDIO_FORMATS.md) |
| `udf`, `mpeg-ps` | filesystem descriptors, PS/PES routing, picture PTS; [disc rules](DVD_NAVIGATION.md) |
| `dvd-ifo`, `dvd-menu`, `cea608` | routes, VM/NAV/SPU commands, caption memories |
| `media-io`, `mmc` | block traits, CDB construction, checked sector reads |
| `player-core` | presentation types, audio-master timing, control, epochs, credits |
| `playback` | common route checks, output format, subpicture/DTS routing, seek planner |
| `companion-protocol` | MMC and A/V wire codecs; [protocol](COMPANION.md) |
| `frame-pool` | cloneable, generation-checked PSRAM frame leases |
| `linux-scsi` | SG v3 and BSG v4 adapters with isolated UAPI ioctls |

`mpeg2` uses bounded `alloc`; `frame-pool` and platforms use `std`.
Scalar kernels are the reference. P4 selects PIE through codec traits;
platforms own unsafe and architecture code. The P4 engine owns routes,
decode lifecycle, and cancellation. `DriveBackend`, `ControlBackend`, and
`OutputBackend` separate control from USB framing. Restart joins old decode,
sets up output, then publishes the epoch. Consumed samples time presentation.

`FrameStore::try_allocate` supplies writable storage; `freeze` makes it
immutable. Two I/P anchors, one candidate, and queues need storage.
Errors give absolute byte/bit positions; unsupported syntax returns
`DecodeError::Unsupported`. `visible-hash` enables host SHA-256.

## Planned P4 presentation

P4 will own kiosk state and compose video, subtitles, menu highlights,
captions, and UI into complete frames for USB host and future DSI output.
The host will forward inputs and supply drive I/O, audio, and timing.

Today the host composites P4 overlays and caption snapshots and runs the
[kiosk](KIOSK.md). Migration needs a compositor before output, embedded fonts,
and updates while paused or without a disc. Keep decoder reference pictures
unchanged. DSI output is not implemented.

## MPEG-2 subset

| Area | Accepted |
| --- | --- |
| Stream | MPEG-2 Main Profile at Main Level, 4:2:0, at most 720x576 |
| Picture | progressive/interlaced I/P/B frames; I/I, I/P, P/P, B/B field pairs |
| DCT and scale | frame/field DCT, default or downloaded matrices, linear/nonlinear scale |
| Codes | default/alternate intra VLC and scan; intra DC precision 0–3 |
| Motion | forward/backward/bidirectional frame/field, 16x8 field, dual-prime, skips, syntax-only concealment vectors |
| Output | legal field-order/repeat-first-field cadence, immutable planar 8-bit YUV420 |

See [MPEG-2 decoder](MPEG2.md) for extension handling, rejected syntax,
error behavior, and specification clauses.
