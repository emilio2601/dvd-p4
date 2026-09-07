# Host companion

## Purpose

`dvd-p4-host` is one executable that connects an ESP32-P4 player to platform
services. The session multiplexes raw SCSI commands, decoded PCM and YUV420,
receiver credits, presentation clocks, and recovery. K3 is the first Linux
deployment, not an architecture boundary.

The host does not parse DVD files, navigation data, program streams, or codecs.
Portable media crates and the P4 own that work. Platform code owns device I/O,
allocation, threads, clocks, logging, and presentation.

```text
P4 link/session ─┬─ SCSI service ── optical drive
                 ├─ PCM queue ───── audio device
                 ├─ YUV queue ───── display
                 └─ credits and rendered-sample clock
```

## Interfaces

- `P4Link`: framed, ordered, full-duplex bytes.
- `MmcTransport`: synchronous raw CDB execution with status, sense, residual,
  and duration preserved.
- `AudioSink`: canonical PCM submission and a rendered-sample clock.
- `VideoSink`: format configuration and timestamped presentation or late drop.

The implementation may use multiple crates while producing one executable.
Other operating systems replace the platform backends without changing the
session, storage, or presentation policy.

## Version 2 wire protocol

Playback uses an ordered byte stream; USB packet boundaries are irrelevant.
Each message begins with this little-endian header:

```text
offset  size  field
0       4     magic = "D4AV"
4       1     version = 2
5       1     kind
6       2     flags; bit 0 is END
8       4     message/request/frame id
12      4     payload length, at most 16 KiB
```

The P4 sends `HELLO` and the host returns `CAPABILITIES`. M3 requires the MMC,
audio, video, and presentation-clock feature bits, a 16 KiB frame payload, a
128 KiB MMC transfer, dimensions through 720x576, and nonzero bounded credits.
Session messages use id zero; MMC requests and A/V streams use their own
monotonic nonzero identifiers. Unknown kinds, flags, reserved fields, invalid
identifiers, oversized payloads, or messages in the wrong state are fatal.

Credits are receiver-owned storage capacity. Audio credits count sample frames;
video credits count complete frames. Initial credit follows accepted stream
configuration and returns only after storage is reusable. Audio is never
intentionally discarded. Video may be dropped only after a complete frame
reaches the presentation boundary.

`AUDIO_CONFIG` fixes an epoch and the canonical interleaved signed little-endian
16-bit, 48 kHz stereo format. `AUDIO_DATA` contains the epoch, unwrapped 90 kHz
PTS, absolute first-sample index, frame count, and exactly four bytes per frame.
Packets are nonempty and contiguous. PTS must agree with the sample index within
90 ticks; a larger discontinuity starts a new epoch.

`CLOCK` reports the audio epoch, sample rate, rendered sample position,
corresponding monotonic nanoseconds, queued frames, and underruns. Rendered
samples—not USB arrival or enqueue time—are the presentation master.

`VIDEO_CONFIG` fixes epoch, visible dimensions, planar YUV420, limited range,
colour matrix, frame rate, and display aspect. `VIDEO_FRAME` supplies timing and
total packed length; contiguous offset-addressed `VIDEO_DATA` chunks carry Y,
Cb, then Cr, with END only on the final chunk. Coded padding never crosses the
wire. The host letterboxes or pillarboxes rather than assuming square pixels.

Every A/V message carries an epoch. A discontinuity increments it, resets sample
indices, and atomically flushes old A/V state without cancelling an unrelated
MMC command. `END_STREAM` drains a normal epoch; framing and backend failures
tear down the complete session generation.

## Linux backends

The K3 profile uses USB CDC ACM, CPAL, and a Winit/Glium EGL renderer. CPAL
selects the platform's 48 kHz stereo output through ALSA or PipeWire. Winit uses
the existing Wayland compositor, which retains DRM master, modesetting,
hotplug, and input ownership. A compositor-free DRM/KMS backend may be added
later behind the same video boundary.

Linux optical passthrough supports both userspace SCSI ABIs:

- SG v3 (`struct sg_io_hdr`) for `/dev/sg*` and `/dev/sr*`;
- BSG v4 (`struct sg_io_v4`) for `/dev/bsg/*`.

The layouts and field semantics come from Linux 6.18 UAPI
`include/uapi/scsi/sg.h` and `include/uapi/linux/bsg.h`. The backend resolves
device symlinks, selects the ABI from the resolved device class, and validates
sense lengths, status widths, and residual ranges before constructing the
portable completion.

Authoritative references:

- [Linux BSG UAPI](https://github.com/torvalds/linux/blob/v6.18/include/uapi/linux/bsg.h)
- [Linux SG UAPI](https://github.com/torvalds/linux/blob/v6.18/include/uapi/scsi/sg.h)
- [Linux SCSI configuration](https://github.com/torvalds/linux/blob/v6.18/drivers/scsi/Kconfig)

## Runtime policy

`dvd-p4-host play LINK_DEVICE DRIVE_DEVICE` runs the version-2 session. A
bounded state machine validates handshake capabilities, stream ordering,
identifiers, epochs, sample continuity, chunk offsets, and receiver-owned
credits. One reader owns inbound framing, one writer serializes every outbound
message, and an isolated worker executes SCSI requests.

The audio device is opened once. A discontinuity first synchronously flushes
queued video frames, then resets the existing audio stream to the new epoch;
old clock state and queued PCM cannot cross that boundary. The audio callback
returns storage credit only after consuming samples. Callback starvation,
callback-lock contention, and backend errors contribute to the reported
underrun count.

Audio is the presentation master. Complete video frames are checked against its
rendered-sample clock when queued and again at the presentation boundary. Late
frames are released without display. A normal end drains both sinks; a fatal
backend or framing error tears down the complete session generation.

After a transport failure the P4 snapshots the current CDC DTR generation and
does not renegotiate until it ends, so a new HELLO cannot be appended to an
abandoned partial frame. Input and output FIFOs are drained as part of that
explicit recovery boundary.

## Commands

```sh
# Platform probes
cargo run --release -p dvd-p4-host -- probe-audio
cargo run --release -p dvd-p4-host -- probe-video
cargo run --release -p dvd-p4-host -- probe-drive /dev/bsg/1:0:0:0

# SCSI-only protocol v1
cargo run --release -p dvd-p4-host -- \
  serve LINK_DEVICE /dev/bsg/1:0:0:0

# Unified SCSI and A/V protocol v2
XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=wayland-kiosk \
  cargo run --release -p dvd-p4-host -- \
  play LINK_DEVICE /dev/bsg/1:0:0:0
```

MMC command semantics and the frozen version-1 drive profile are specified in
`MMC_DESIGN.md`.
