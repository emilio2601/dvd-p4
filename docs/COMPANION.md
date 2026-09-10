# Host companion

`dvd-p4-host` is one executable. It links an ESP32-P4 player to an optical
drive, an audio device, and a display over USB CDC. One session multiplexes
raw SCSI commands, PCM, YUV420 frames, receiver credits, clocks, and recovery.

## Purpose

The player plays one title from a short, self-authored, unencrypted DVD-Video
disc. Portable `no_std` crates own UDF, IFO, program stream, MPEG-2, and DVD
LPCM parsing, MMC command construction, checked block reads, and address
types. Address types are distinct: absolute disc LBA, Video Manager-relative
sector, Video Title Set-relative sector, logical VOB-set-relative sector, and
IFO-relative byte offset. Conversions use checked bases. When UDF and IFO
locate the same object at different addresses, the disc is malformed. Split
numbered VOB files form one checked logical VOB set. The ESP32-P4 owns drive control, navigation, demultiplexing,
decoding, LPCM unpacking, and bounded PSRAM buffers. Host platform code
owns device I/O, allocation, threads, clocks, logging, buffering, and
presentation. The host does not open VOB files or parse DVD
metadata, program streams, or codecs.

Playback path: probe the drive (unit attention, capacity, 2048-byte blocks),
mount UDF 1.02 (`dvd-p4-udf`), locate `VIDEO_TS/VIDEO_TS.IFO`, resolve the
first title's VTS, program chain, and cells, read cell extents, route MPEG-2
video and the selected DVD LPCM substream with PES PTS (`dvd-p4-mpeg-ps`),
decode visible YUV420, unpack canonical interleaved signed little-endian
48 kHz stereo PCM, and send both under receiver credit. Supported: sequential
play of the numbered first-title VOB set with the first DVD LPCM substream of
the required format. Rejected: IFO-directed title, cell, and audio-stream
selection. Acceptance disc: `docs/TESTING.md`.

## Interfaces

`P4Link`: framed, ordered, full-duplex bytes. `MmcTransport`: synchronous raw
CDB execution. `AudioSink`: canonical PCM submission and a rendered-sample
clock. `VideoSink`: format configuration, timestamped presentation, late drop.

```text
P4 link/session ─┬─ SCSI service ── optical drive
                 ├─ PCM queue ───── audio device
                 ├─ YUV queue ───── display
                 └─ credits and rendered-sample clock
```

## Wire protocol version 2

The link is an ordered byte stream. USB packet boundaries have no meaning.
Header integers are little-endian. CDB and SCSI response fields keep their
big-endian order. 16-byte header:

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | magic `D4AV` |
| 4 | 1 | version: 2 (`play`), 1 (`serve`, the frozen drive-RPC profile) |
| 5 | 1 | kind |
| 6 | 2 | flags: bit 0 END, others zero |
| 8 | 4 | id. Zero only for session messages |
| 12 | 4 | payload length, at most 16 KiB |

| Kind | Name | Payload, fields in order |
|---|---|---|
| `01h` | HELLO | From the P4. Id and flags zero. Version 1: `max_frame_payload` u32, `max_mmc_transfer` u32 |
| `02h` | CAPABILITIES | Same layout. Required: 16 KiB frame payload, 128 KiB MMC transfer, and in version 2 the MMC, audio, video, and clock feature bits, 720x576 dimensions, nonzero bounded credits |
| `10h` | MMC_REQUEST | END set. 28 bytes: LUN u8 (only 0), CDB length u8 (1 to 16), direction u8 (0 none, 1 from drive, 2 to drive), reserved u8, transfer length u32 (at most 128 KiB, 0 for none, else nonzero), timeout u32 ms (nonzero), CDB 16 bytes zero-padded |
| `11h` | MMC_DATA | offset u32, then at most 16,380 bytes |
| `12h` | MMC_COMPLETE | END set. 16-byte prefix: SCSI status u8, sense length u8, host status u16, driver status u16, reserved u16, residual u32, duration u32 ms. Then at most 252 sense bytes |
| `20h` | AUDIO_CONFIG | Epoch. Interleaved signed little-endian 16-bit, 48 kHz, stereo |
| `21h` | AUDIO_DATA | Epoch, unwrapped 90 kHz PTS, absolute first-sample index, frame count, exactly 4 bytes per frame. Nonempty, contiguous |
| `30h` | VIDEO_CONFIG | Epoch, visible dimensions, planar YUV420, limited range, colour matrix, frame rate, display aspect |
| `31h` | VIDEO_FRAME | Timing and total packed length |
| `32h` | VIDEO_DATA | Offset-addressed contiguous chunks: Y, Cb, Cr. END only on the last chunk. No coded padding |
| `40h` | CREDIT | Receiver returns storage capacity |
| `41h` | CLOCK | Audio epoch, sample rate, rendered sample position, monotonic ns, queued frames, underruns |
| `42h` | END_STREAM | Drains a normal epoch |
| `7fh` | ERROR | END set. code u16, reserved u16, optional UTF-8 text |

- MMC requests and A/V streams use their own monotonic nonzero ids after
  HELLO and CAPABILITIES. One MMC request is live.
- Fatal: unknown kinds, flags, reserved fields, invalid ids, oversized
  payloads, noncontiguous data, premature EOF, wrong-state messages.
- MMC_DATA chunks are nonempty and contiguous from offset zero. END only on
  the last nonempty chunk. No valid bytes, no data frame. All write bytes
  arrive before execution. All read bytes arrive before completion. Read
  length is transfer length minus residual. Status and sense pass through.
- ERROR codes: 1 malformed frame, 2 invalid state, 3 unsupported capability,
  4 local I/O failure, 5 timeout. No trustworthy completion sends 4.
- Credits are receiver-owned storage: audio in sample frames, video in
  complete frames. Initial credit follows an accepted configuration and
  returns after storage is reusable. All audio is played. Video drops only
  after a complete frame reaches presentation.
- A link byte drop is not fatal. The host discards the partial picture or MMC
  transfer, realigns on the next frame header, and returns the credit of each
  unit the peer sent that did not arrive: one per skipped video identifier,
  and the audio sample frames skipped between packets, which the sink plays
  as silence. More than 8 realignments in 2 s end the session.
- PTS must match the sample index within 90 ticks. A larger discontinuity
  starts a new epoch. CLOCK queued frames include the software queue and a
  future callback buffer.
- Every A/V message carries an epoch. A discontinuity increments it, resets
  sample indices, and flushes old A/V state atomically. An unrelated MMC
  command continues.

### Diagnostic stream protocol

The `usb-test` firmware feature uses ASCII lines ended by LF on the same CDC
link.

| Host | Firmware |
|---|---|
| `DVDP4-PING/2` | `DVDP4-PONG/2` |
| `DVDP4-STREAM/2 BYTES`, then BYTES octets | `DVDP4-READY/2 bytes=BYTES`, then `DVDP4-OK/2 bytes= frames= elapsed_us= input_mib_s= fps= checksum= transport=usb_crc+byte_count` |
| `DVDP4-SELFTEST/1` | `DVDP4-SELFTEST-OK/1 motion_cases= idct_cases= quantization_cases= result=exact` |
| `DVDP4-BENCH/1 BYTES ITERATIONS FNV1A64`, then BYTES octets | `DVDP4-BENCH-READY/1 bytes= iterations=`, then `DVDP4-BENCH-OK/1 bytes= iterations= frames_per_iteration= decoded_frames= cycles_per_frame= fps= checksum= fnv1a64=` |
| any failure | `DVDP4-ERR/1 ...` |

- The host waits for READY before payload. Version 2 STREAM relies on USB bulk
  CRC, retry, and the declared byte count. Version 1 keeps the FNV-1a-64 guard.
- BENCH accepts up to 1 MiB and measures repeated CPU0 decode cycles only.
- On failure the firmware drains the declared bytes first. A bounded read
  timeout cancels an inactive sender.
- Timing runs from READY to elementary-stream EOF: USB ingress, backpressure,
  decode, and frame accounting. `fps` is end-to-end. Check with `--min-fps`.
- Input: one video elementary stream in the `docs/MPEG2.md` subset, with no
  program, transport, or VOB framing and no presentation pacing.

## MMC drive layer

`dvd-p4-mmc` is `no_std`. It owns command construction, raw completion values,
the drive-RPC codec, probing, and checked 2048-byte block reads. Platform code
owns file and USB I/O, device discovery, and retry delays. Supported read-only
commands: INQUIRY, TEST UNIT READY with fixed-format sense to clear unit
attention, REQUEST SENSE for backends without automatic sense, READ CAPACITY,
bounded READ (12). Any CDB up to 16 bytes is accepted.

- `MmcTransport::execute` takes an owned CDB, direction, exact transfer
  length, timeout, and a caller-owned buffer of that length. One call is
  outstanding per instance. A backend error means no trustworthy completion.
  Otherwise the result keeps raw SCSI, host, and driver status, residual,
  duration, and sense. A negative or over-request residual is a local I/O
  failure.
- `DvdMmcDevice::probe` runs INQUIRY, TEST UNIT READY with at most 4
  consecutive fixed-format UNIT ATTENTION reports, and READ CAPACITY.
  `BlockDevice` requires peripheral type 5, removable media, and 2048-byte
  blocks. Reads chunk at 32 sectors (64 KiB), under the 240-sector Linux
  usb-storage limit, check the probed range, and reject status failure or
  nonzero residual.

| Document | Clauses |
|---|---|
| MMC-6, INCITS 468-2010, T10/1836-D rev 2g, 11 December 2009, <https://www.t10.org/members/w_mmc6.htm> | 3.8 byte order. 5.3.3, 6.8 INQUIRY, 36-byte minimum. 6.15, 6.15.2, 6.15.3 READ (12). 6.18 READ CAPACITY. 6.30, 3.1.1 to 3.1.2 REQUEST SENSE. 6.44 TEST UNIT READY |
| SPC-3, INCITS 408-2005, T10/1416-D rev 23, 4 May 2005, <https://www.t10.org/drafts.htm> | 4.5.3, 4.5.6 fixed-format sense, sense keys. 6.4 INQUIRY. 6.27 REQUEST SENSE. 6.33 TEST UNIT READY |
| SAM-5, INCITS 515-2016, T10/2104-D rev 21, 22 July 2015, same index | 5.3 status. GOOD (`00h`) is success |
| USB MSC Bulk-Only Transport rev 1.0, 1999, <https://www.usb.org/sites/default/files/usbmassbulk_10.pdf> | 3.1 to 3.4 reset, LUN discovery, packet order, queueing. 5.1, 5.2 CBW, CSW. 5.3.3 to 5.3.4 status validation, reset recovery. 6 data-phase cases. Governs `UsbBotMmcTransport` |

Tests transcribe subset fields by hand, assert exact big-endian bytes and
literal header bytes, script fake transports, and feed every frame split
through the incremental decoder. Fixtures do not call production encoders.

## Linux backends

| Boundary | Backend |
|---|---|
| `P4Link` | USB CDC ACM |
| `AudioSink` | CPAL. Selects the 48 kHz stereo output through ALSA or PipeWire |
| `VideoSink` | Winit/Glium EGL on the Wayland compositor. The compositor keeps DRM master, modesetting, hotplug, and input |
| `MmcTransport` | SG v3 `struct sg_io_hdr` for `/dev/sg*` and `/dev/sr*`. BSG v4 `struct sg_io_v4` for `/dev/bsg/*` |

Layouts: Linux 6.18 UAPI `include/uapi/scsi/sg.h`, `include/uapi/linux/bsg.h`,
`drivers/scsi/Kconfig` at <https://github.com/torvalds/linux/blob/v6.18/>. The
backend resolves symlinks, selects the ABI from the device class, and
validates sense lengths, status widths, and residual ranges.

## Runtime policy

- One reader owns inbound framing. One writer serializes outbound messages. An
  isolated worker executes SCSI.
- The audio device opens once. A discontinuity flushes queued video
  synchronously, then resets the audio stream to the new epoch. Old clock state
  and queued PCM do not cross. The callback returns credit after it consumes
  samples. Callback starvation, lock contention, and backend errors count as
  underruns.
- The host letterboxes or pillarboxes to the display aspect. It does not
  assume square pixels.
- Rendered audio samples are the presentation master. Video is checked against
  that clock when queued and at presentation. Late frames are dropped.
- A normal end drains both sinks. A fatal backend or framing error tears down
  the session generation.
- After a transport failure the P4 snapshots the CDC DTR generation, drains
  both FIFOs, and sends the next HELLO only after that generation ends.

## Commands

```sh
cargo run --release -p dvd-p4-host -- probe-audio
cargo run --release -p dvd-p4-host -- probe-video
cargo run --release -p dvd-p4-host -- probe-drive /dev/bsg/1:0:0:0
# SCSI-only protocol v1
cargo run --release -p dvd-p4-host -- \
  serve LINK_DEVICE /dev/bsg/1:0:0:0
# SCSI and A/V protocol v2
XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=wayland-kiosk \
  cargo run --release -p dvd-p4-host -- \
  play LINK_DEVICE /dev/bsg/1:0:0:0
```

## Future transports

`UsbBotMmcTransport` (P4 USB-host drive backend, same media traces and
digests), a DRM/KMS `VideoSink`, and a vendor-specific bulk interface for the
diagnostic protocol. A USB bulk-only backend follows a failed CSW with REQUEST
SENSE and does transport reset recovery inside the backend.

## Provenance

No existing DVD, player, or codec source was inspected. CDC transport:
ESP-IDF v5.5.3 `tusb_serial_device` example and `esp_tinyusb` 2.2.1
(`components_esp32p4.lock`). UDF (ECMA TR/112 Part 7, UDF 1.02, clauses 6.9
to 6.9.2, ECMA-167), Program Stream (ITU-T H.222.0, 10/2014), and DVD LPCM
clause maps are in `docs/DVD_FORMATS.md`. MPEG-2 is in `docs/MPEG2.md`. IFO
navigation requires its own authorized clause map before implementation.
Licensed DVD specifications, commercial sectors, and decoded derivatives stay
outside the repository (`docs/PROVENANCE.md`).
