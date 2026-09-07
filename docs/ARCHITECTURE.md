# Architecture

## Dependency direction

Platform applications own files, SD cards, ESP-IDF services, allocation policy,
display, audio, and user input. Format and codec crates do not depend on a
platform crate.

The current implemented dependency shape keeps media interpretation out of the
host companion:

```text
platform/host ─┬─ companion-protocol ── mmc ── media-io
               ├─ player-core
               ├─ CPAL + Glium/Glutin/Winit
               └─ linux-scsi ────────── mmc
platform/esp32p4 ─┬─ udf ── media-io
                  ├─ mpeg-ps
                  ├─ mmc
                  ├─ mpeg2
                  ├─ player-core
                  └─ frame-pool ── mpeg2
```

The ESP package uses the reusable frame pool with a PSRAM allocation factory.
`mmc` provides the portable M0 command, proxy-wire, probe, and block adapter
boundary. `linux-scsi` selects BSG v4 for `/dev/bsg/*` and SG v3 for ordinary
`/dev/sg*` and `/dev/sr*` paths. The
host's `play` command connects that drive service to the version-2 session,
CPAL's platform audio adapters, and a Wayland/EGL-first Glium renderer. The SCSI
worker remains independent of the audio callback and main-thread video loop.

Higher-level playback orchestration continues entering through `player-core`,
which owns credit accounting, audio-master scheduling, presentation-order video
PTS unwrapping, and bounded missing-PTS inference. `mpeg-ps` binds PES PTS values
to picture-start byte offsets so decoder reordering cannot exchange timestamps
between frames.

The first planned DVD-Video vertical slice uses one portable host companion as
a raw MMC service and A/V sink while keeping all disc interpretation on the
ESP32-P4. Its first deployment profile is the Linux K3 board:

```text
DVD drive -> host SCSI service -> P4 MmcTransport -> media-io
                                                  -> dvd-fs -> dvd-ifo
                                                  -> mpeg-ps -> mpeg2 -> YUV420
                                                             -> dvd-lpcm -> PCM
host A/V sinks <- bounded companion transport <---------------------+
```

The host SCSI service and future P4 USB-host implementation are interchangeable
`MmcTransport` backends. UDF locates extents, while IFO and navigation values
use explicitly typed disc-, title-set-, and VOB-relative sector coordinates.
The scope, milestones, and acceptance criteria are defined in
`DVD_VIDEO_MVP.md`. `HOST_COMPANION.md` defines the single-executable host
boundary and its replaceable operating-system backends.

The MPEG-2 decoder consumes arbitrary byte chunks. It does not open files or
read sectors. This lets the same decoder receive data from a host file, a VOB
demuxer, an SD file, an ISO extent, or eventually a USB optical drive.

## `no_std` decoder policy

`mpeg2` and the low-level media contracts compile without `std`. They may use
`alloc` for bounded dynamic data, while full decoded frames come from an explicit
frame store supplied by the caller. Platform applications use `std`; ESP32-P4 runs
Rust `std` on ESP-IDF.

Benefits:

- OS, filesystem, thread, clock, and hardware dependencies cannot leak into the
  decoder core.
- The same reconstruction code runs on the host, ESP-IDF, and a possible future
  bare-metal test harness.
- Large allocations and PSRAM placement remain explicit at the platform boundary.
- The core dependency graph stays small and easier to audit for embedded support.

Costs:

- Some otherwise useful crates require `std` or careful feature selection.
- Error reporting, logging, collections, and test helpers require small adapters.
- Allocator/frame-pool interfaces add design work and lifetime complexity.
- Host-only tools must live outside the decoder instead of being convenient
  methods on decoder types.
- It does not inherently improve speed, and because the ESP application uses
  `std`, it does not by itself remove the standard library from firmware.

Revisit this choice if `no_std` begins forcing substantial duplicated code or
blocking a clearly valuable dependency. Until then, the boundary is inexpensive
and aligns with the decoder's deterministic streaming design.

## Current and planned crate boundaries

Implemented portable crates:

- `companion-protocol`: version-2 MMC/A/V framing and payload codecs; it is not
  frozen until the physical P4 endpoint and host pass a hardware session.
- `media-io`: sequential, random-access, and block-device contracts.
- `mmc`: MMC transport, M0 proxy framing, read-only drive probing, and bounded
  DVD-sector reads.
- `mpeg2`: MPEG-2 video elementary-stream syntax and reconstruction for the
  sole current contract in `docs/MPEG2_SUBSET.md`.
- `mpeg-ps`: bounded incremental MPEG-2 Program Stream/PES routing and fixed
  PTS-to-picture-source association.
- `udf`: constrained validated UDF 1.02 descriptor and path reader.
- `frame-pool`: bounded, cloneable frame ownership and recycling over a
  caller-supplied allocation factory.
- `player-core`: audio-master presentation timing, video PTS unwrap/inference,
  epoch validation, and bounded receiver-credit accounting.

Implemented platform crates:

- `linux-scsi`: safe `MmcTransport` adapters over Linux BSG v4 and SG v3, with
  UAPI declarations and synchronous ioctls isolated from the portable crates.

Planned boundaries, to be added only when their milestones require them:

- `dvd-fs`: any DVD-specific filesystem policy beyond the implemented UDF
  reader.
- `dvd-ifo`: typed VMG/VTS/PGC/cell structures.
- `dvd-vm`: parsed instructions and explicit register/control state.
- `dvd-nav`: title, cell, VOBU, menu, still, and stream-selection state.
- `dvd-spu`: subpicture assembly, control, RLE, palette, and overlays.
- `dvd-lpcm`: DVD LPCM packet metadata and sample unpacking into the canonical
  PCM contract.
- `ac3`: AC-3 syntax, transforms, channel decode, and stereo downmix.
- additional `player-core` policy: decode scheduling and higher-level playback
  orchestration.

Only the crates needed by the active milestone should contain implementation
code. The planned boundaries are documented now to avoid a monolithic player
crate, but their names and exact APIs are not current contracts.

## Memory ownership

Codec metadata, VLC tables, predictors, and macroblock scratch are logically hot.
Full YUV frames are logically large. The decoder requests unique writable
frames through `FrameStore::try_allocate`, then freezes each completed frame
into an immutable cloneable handle. The host wraps the original pixel allocation
in a shared owner; ESP32-P4 uses generation-checked, reference-counted PSRAM
pool leases supplied by `frame-pool`.

Decoding is pull-based. Each `step` consumes an explicit input prefix and yields
at most one event, `NeedInput`, or `NeedFrame`. Temporary pool exhaustion retains
the validated pending picture; retries consume no additional input until a lease
is available. The platform therefore owns waiting, queueing, and cancellation
policy without making allocation pressure a terminal stream error.

Visible-frame SHA-256 support is an optional codec feature used by host tests and
fuzzing. The ESP package disables it, leaving hashing and its dependencies out of
firmware until a hardware diagnostic path needs them.

Owned output handles may cross a bounded task queue while the decoder retains
up to two I/P anchors for B prediction and one writable candidate. B pictures
are never retained as references. Pixel storage is recycled only after decoder
and presentation ownership are both released. Three slots cover decoder-owned
work; queued or consumer-retained distinct pictures require additional slots.
The portable API does not require a particular reference-counting mechanism,
queue, or thread policy.

## Error model

Incomplete input is streaming state, not malformed input. Syntax errors carry an
absolute byte/bit position and context. Unsupported but valid syntax is reported
separately. Decoder limits bound dimensions, buffered unit size, and frame memory.
