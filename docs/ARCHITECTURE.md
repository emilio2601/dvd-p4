# Architecture

Portable format, codec, and player crates use `no_std`; platform crates own
I/O, allocation, tasks, clocks, and rendering. The host plays an ISO or
optical drive locally. In proxy playback the ESP32-P4 reads DVD structures
and decodes media while the host supplies drive I/O and A/V sinks.
`MmcTransport` separates drive access from output. P4 output currently uses
the host sinks.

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

`mpeg2` uses `alloc` for bounded data. `frame-pool` and platforms use `std`.
Scalar kernels are the reference. P4 selects PIE kernels through codec
traits; unsafe and architecture code stay in platform crates. The P4 engine
owns routes, decoder lifecycle, and cancellation. `DriveBackend`,
`ControlBackend`, and `OutputBackend` separate control from USB framing.
A restart joins the old decoder and publishes an epoch after output setup.
The device's consumed-sample clock controls presentation.

The video decoder obtains a writable frame with
`FrameStore::try_allocate`, then freezes an immutable handle. Each `step`
consumes an exact prefix and returns one event, `NeedInput`, or `NeedFrame`.
`NeedFrame` waits for storage. The decoder holds at most two I/P anchors
and one candidate; output queues need further slots. Syntax errors name
an absolute byte and bit. Syntax outside the subset returns
`DecodeError::Unsupported`. ESP omits the `visible-hash` SHA-256 feature.

## MPEG-2 subset

| Area | Accepted |
| --- | --- |
| Stream | MPEG-2 Main Profile at Main Level, 4:2:0, at most 720x576 |
| Picture | progressive/interlaced I/P/B frames; I/I, I/P, P/P, B/B field pairs |
| DCT and scale | frame/field DCT, default or downloaded matrices, linear/nonlinear scale |
| Codes | default/alternate intra VLC and scan; intra DC precision 0–3 |
| Motion | forward/backward/bidirectional frame/field, 16x8 field, dual-prime, skips, syntax-only concealment vectors |
| Output | legal field-order/repeat-first-field cadence, immutable planar 8-bit YUV420 |

GOP headers and user data are accepted. Sequence-display, picture-display,
copyright, and quant-matrix extensions are reported; bounded camera and
ITU-T extensions are skipped. The subset rejects MPEG-1, scalable
profiles, reserved extension IDs, 4:2:2, 4:4:4, oversized pictures, and
damaged-stream concealment. A 4:2:0 stream with
`load_chroma_*_quantiser_matrix` is malformed. H.262 clause 8.1 MPEG-1
decoding is outside the subset.

A P picture uses the latest anchor. B uses the past/future pair; a leading
backward-only or intra B can use past alone. B output is immediate; I/P
output follows H.262 6.1.1.11. A matrix download persists until replacement
or sequence reset; intra DC weight is 8 and all weights are nonzero.
See [MPEG-2 decoder](MPEG2.md) for equations and clauses.
