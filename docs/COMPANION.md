# Host companion

`dvd-p4-host` connects the ESP32-P4 to a drive and A/V devices over one USB
CDC session. The P4 owns UDF, IFO, Program Stream, codec, and navigation work.
The host owns device I/O, buffers, clocks, audio, display, and recovery. Drive
access is `MmcTransport`; presentation uses `AudioSink` and `VideoSink`.
The host also accepts a read-only `iso:PATH` drive for the same P4 decode path.
An image must have a nonzero whole number of 2,048-byte sectors. Use the
commands in `README.md`; update host and P4 binaries together because playback
wire frames have no version field.

The proxy plays a selected sequential `LinearTitle` route with LPCM or AC-3,
chapter and time search, pause, track selection, captions, and DVD overlays.
IFO mapping and seek bounds are in `docs/DVD_NAVIGATION.md`; audio formats are in
`docs/AUDIO_FORMATS.md`. The host's rendered-sample clock is the presentation
master. A silent route uses a pause-aware video clock and opens no audio
device.

## Wire protocol

This section specifies the `play` playback link. It has no protocol version.
The separate `serve` drive-RPC link uses the framing in `mmc::wire`.

The link is an ordered byte stream. USB packet boundaries have no meaning.
Header integers are little-endian. CDB and SCSI response fields keep their
big-endian order. 16-byte header:

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | magic `D4AV` |
| 4 | 1 | kind |
| 5 | 1 | reserved, zero |
| 6 | 2 | flags: bit 0 END, others zero |
| 8 | 4 | id. Zero only for session messages |
| 12 | 4 | payload length, at most 16 KiB |

| Kind | Name | Payload, fields in order |
|---|---|---|
| `01h` | HELLO | From the P4. END set, id zero. 32-byte capability layout below |
| `02h` | CAPABILITIES | END set, id zero. At offsets 0, 4, 8, 12: payload limit, MMC limit, feature bits, audio credit (u32). At 16, 18, 20: video credit, width, height (u16). Initial logical audio track u16 at 22 (1 through 8), meaningful host to P4. One-based title u16 at 24, chapter u16 at 26; meaningful host to P4. Reserved u32 at 28. Required: 16 KiB payload, 128 KiB MMC transfer, MMC/audio/video/clock features, 720x576, nonzero bounded credits. Feature bit 4 selects first-play navigation and menu button input |
| `10h` | MMC_REQUEST | END set. 28 bytes: LUN u8 (only 0), CDB length u8 (1 to 16), direction u8 (0 none, 1 from drive, 2 to drive), reserved u8, transfer length u32 (at most 128 KiB, 0 for none, else nonzero), timeout u32 ms (nonzero), CDB 16 bytes zero-padded |
| `11h` | MMC_DATA | offset u32, then at most 16,380 bytes |
| `12h` | MMC_COMPLETE | END set. 16-byte prefix: SCSI status u8, sense length u8, host status u16, driver status u16, reserved u16, residual u32, duration u32 ms. Then at most 252 sense bytes |
| `20h` | AUDIO_CONFIG | Epoch u32 at 0. For PCM: sample rate u32 at 4 (48000), channels u8 at 8 (2), sample format u8 at 9 (1 for signed little-endian 16-bit), reserved u16 at 10 (zero). For silent output: all eight bytes after the epoch are zero. Silent output opens no audio device and grants no PCM credit. Total 12 bytes |
| `21h` | AUDIO_DATA | Epoch, unwrapped 90 kHz PTS, absolute first-sample index, frame count, exactly 4 bytes per frame. Nonempty, contiguous |
| `22h` | AUDIO_END | END set, id zero. Epoch u32 at 0 and exclusive final sample index u64 at 4. Total 12 bytes. The index must match accepted PCM. Later PCM in this epoch is rejected |
| `30h` | VIDEO_CONFIG | Epoch, visible dimensions, planar YUV420, limited range, colour matrix, frame rate, display aspect |
| `31h` | VIDEO_FRAME | 24-byte timing and packed-length prefix. Eight-byte rectangle follows when overlay flag bit 3 is set. Optional 11,520-byte complete caption snapshot follows. No snapshot means blank caption memories |
| `32h` | VIDEO_DATA | Offset-addressed contiguous chunks: Y, Cb, Cr. END only on the last chunk. No coded padding |
| `33h` | OVERLAY_DATA | Same frame id as VIDEO_FRAME. Offset u32, then contiguous rectangle RGBA bytes. Starts after final VIDEO_DATA; END only on final overlay chunk |
| `40h` | CREDIT | Receiver returns storage capacity |
| `41h` | CLOCK | Audio epoch, sample rate, rendered sample position, monotonic ns, queued frames, underruns |
| `42h` | END_STREAM | Drains a normal epoch |
| `43h` | VIDEO_CLOCK | END set, id zero, host to P4. Epoch u32 at 0, current PTS u64 at 4 (90 kHz), monotonic nanoseconds u64 at 12. Total 20 bytes. Used before audio establishes an anchor. Pause time does not advance PTS. Stale epochs are discarded; future epochs and regressing observations are rejected |
| `50h` | SELECT_CHAPTER | END set, strictly increasing nonzero request id. Title u16, chapter u16; both one-based |
| `51h` | SELECTION_RESULT | END set. Request id, or zero for initial/configuration status. Epoch u32, selected title u16, selected chapter u16, chapter count u16, applied u8 (0 rejected, 1 applied), reserved u8. Chapter count zero identifies a navigator-owned route only when first-play is negotiated |
| `52h` | SET_PAUSED | END set, increasing nonzero control id. Current epoch u32, paused u8 (0 resume, 1 pause), three zero bytes |
| `53h` | PAUSE_STATE | Same payload as SET_PAUSED. Matching request id, or zero after epoch configuration |
| `54h` | SELECT_AUDIO | END set, increasing nonzero control id. Logical track u16, one-based |
| `55h` | AUDIO_SELECTION_RESULT | END set. Matching request id, or zero after configuration. Epoch u32, selected track u16, supported-track mask u8 (track 1 is bit 0; track and mask are both zero for a silent route), applied u8 (0 rejected, 1 applied) |
| `56h` | SEEK | END set, increasing nonzero control id. Current epoch u32, four zero bytes, absolute 720 kHz target u64 |
| `57h` | SEEK_RESULT | END set, matching nonzero request id. New epoch u32, four zero bytes, resolved 720 kHz target u64 |
| `58h` | SELECT_SUBTITLE | END set, increasing nonzero control id. Logical subtitle track u16, 1 through 32 |
| `59h` | SUBTITLE_SELECTION_RESULT | END set. Matching id, or zero after configuration. Epoch u32, track u16, applied u8, zero u8, supported-track mask u32, four zero bytes. Track zero requires an empty mask |
| `5ah` | SET_OVERLAY_STATE | END set, nonzero control id. Epoch u32, caption channel u8 (0=off, 1..4=CC1..CC4), normal subtitles u8 (0 or 1), two zero bytes |
| `5bh` | OVERLAY_STATE | END set. Matching control id, or zero after configuration. Same eight-byte payload as SET_OVERLAY_STATE |
| `5ch` | ACTIVATE_MENU_BUTTON | Host to P4. END set, increasing nonzero control id. One u8 button number (1 through 36); zero selects the authored default. The P4 validates the number against the active NAV button table and runs its command after route decoding ends |
| `5dh` | MENU_WAITING | P4 to host. END set, id zero. Two u8 values: NAV button count (0 through 36) and preferred button (0 through count). The P4 sends it at an indefinite menu still. The host suspends its peer-silence watchdog until a button request or a new video epoch |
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
- CREDIT and CLOCK frames for an epoch the P4 has already left are ignored:
  they were in flight when the discontinuity crossed the link. An epoch the
  P4 has not announced is a protocol violation.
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

## MMC and host backends

`dvd-p4-mmc` is `no_std`. It constructs CDBs, preserves raw completion values,
probes read-only drives, and reads checked 2,048-byte blocks. Supported
commands are INQUIRY, TEST UNIT READY with fixed-format UNIT ATTENTION sense,
REQUEST SENSE, READ CAPACITY, and bounded READ (12). Any CDB up to 16 bytes
can pass through `MmcTransport::execute`. One call is outstanding per instance.
A backend failure has no trustworthy completion; a negative or over-request
residual is a local I/O failure. Probe accepts at most four consecutive UNIT
ATTENTION reports, then requires peripheral type 5, removable media, and
2,048-byte blocks. Reads use at most 32 sectors (64 KiB), below Linux
usb-storage's 240-sector limit, and reject nonzero residuals.

| Document and edition | Governing clauses |
| --- | --- |
| [MMC-6](https://www.t10.org/members/w_mmc6.htm), INCITS 468-2010, T10/1836-D rev 2g, 2009-12-11 | 3.8; 5.3.3; 6.8; 6.15.2–6.15.3; 6.18; 6.30; 3.1.1–3.1.2; 6.44 |
| [SPC-3](https://www.t10.org/drafts.htm), INCITS 408-2005, T10/1416-D rev 23, 2005-05-04 | 4.5.3, 4.5.6, 6.4, 6.27, 6.33 |
| SAM-5, INCITS 515-2016, T10/2104-D rev 21, 2015-07-22 | 5.3; GOOD (`00h`) is success |
| [USB MSC Bulk-Only Transport 1.0](https://www.usb.org/sites/default/files/usbmassbulk_10.pdf), 1999 | 3.1–3.4; 5.1–5.3.4; 6 data-phase cases |

A tty path selects kernel CDC ACM. `usb[:VVVV:PPPP[:SERIAL]]` selects raw
CDC or USB mass storage through `nusb`. On Linux, the raw backend detaches
its kernel class driver for the claim and needs `/dev/bus/usb` permission.
On macOS, Apple class drivers prevent that claim; a `/dev/cu.usbmodem*` tty
link works. A Linux device path selects SG v3 for `/dev/sg*` or `/dev/sr*`
and BSG v4 for `/dev/bsg/*`. UAPI layouts are Linux 6.18
`include/uapi/scsi/sg.h` and `include/uapi/linux/bsg.h` at
<https://github.com/torvalds/linux/blob/v6.18/>. The backend validates
sense lengths, status widths, and residual ranges.

The raw USB drive backend checks the 31-byte CBW, data phase, and 13-byte CSW.
It clears one bulk IN stall before another CSW read. A failed CSW gets an
18-byte REQUEST SENSE. A stalled CBW, phase error, invalid CSW, or timeout
runs Bulk-Only Reset plus both endpoint-halt clears. A recovered failure
returns `DID_ERROR` (`07h`) or `DID_TIME_OUT` (`03h`) and keeps the session.
The `iso:PATH` backend accepts only the project's read-only MMC subset; it
does not emulate a full optical drive.

## Runtime rules

One reader owns inbound frames, one writer serializes outbound frames, and a
worker executes SCSI. Credits represent reusable receiver storage: sample
frames for audio, complete frames for video. The callback returns audio
credit after consumption; video credit returns after the complete picture
and its overlays can be released. A normal end drains both sinks. A fatal
framing or backend error ends the session generation. The P4 sends ERROR
before abandonment when the link works, drains the old CDC FIFOs, and waits
for that DTR generation to end before another HELLO.

An audio underrun does not advance the media clock. The host ends the session
after 15 s without media or 10 s while it waits for an owed P4 frame.
Presentation checks video against rendered audio both when queued and at
display; late frames can drop. A byte-drop recovery discards an incomplete
unit, resynchronizes at a frame header, returns credits for skipped units,
and inserts silence for skipped audio frames. More than eight link realignments
in two seconds end the session. More than eight media resynchronizations in
ten seconds end playback. A media resynchronization resets parsers and codecs
and starts a new epoch at the next sequence header.

Every control request has one pending identifier. A rejected chapter, audio,
or subtitle choice preserves the route and epoch. An applied result means the
new output epoch is configured, not that a picture has displayed. Restart
finishes an outstanding MMC request, cancels old decode and queues, and
reports new A/V configurations before its result. Pause preserves queues and
epoch. A seek while paused can show one preview. A fresh host clock fixes the
played position before an audio or subtitle switch; queued PCM does not
advance it. A/V discontinuity resets sample indices, flushes old A/V state,
and leaves an unrelated MMC command running. In-flight credit/clock frames
from an older epoch are ignored; a future epoch is a protocol error.

`AUDIO_END` gives the exclusive final PCM sample. The host starts any short
remaining buffer, uses the consumed-sample clock until drain, then sends
`VIDEO_CLOCK` from a pause-aware monotonic tail clock. The host fills device
callbacks after the final sample with silence. This silence is not a media
underrun and does not increase the underrun or stall counters. The engine
reports completion at route decode end. A long video tail can still block
completion behind video credit. The bounded regression in `docs/TESTING.md`
reproduces this failure.

## P4 playback status

The shared P4 engine owns route loading, decoder state, control state, and
cancellation; the companion adapter owns USB framing and credits. A physical
LPCM disc completed pause, repeated seek while paused, resume, rejection of
unavailable selections, and normal title end. Generated AC-3, silent,
caption, and subtitle routes have host and selected board checks. These runs
do not establish real-time AC-3 output or interactive P4 menus. The shared
navigator resolves menu routes, but normal P4 input and forced actions are not
connected. AC-3 output can still starve, and completed generated runs have not
cleared intermittent upstream framing failures. The early-audio-end regression
above remains open.

## Picture-associated metadata

A caption snapshot encodes CC1–CC4 in order. Each has 480 row-order cells:
Unicode scalar u32 LE, colour u8 (0–6), and underline/italics/flash bits in
one u8. NUL is transparent. The full payload is 11,520 bytes and is validated
before display. It follows the VIDEO_FRAME prefix and any overlay rectangle;
absence clears captions. A new epoch clears displayed memories, while the
selected channel persists. A picture drop cannot leave the command decoder
behind because the P4 processes captions before output. C and `cc 0..4`
select the displayed channel, including while paused.

VIDEO_FRAME flag bit 3 declares a DVD overlay; bit 4 marks forced display and
requires bit 3. The optional eight-byte rectangle is x, y, width, height as
little-endian u16, inside the configured visible dimensions. OVERLAY_DATA is
contiguous straight-alpha RGBA (`width * height * 4`) with END on the final
chunk. The sender crops transparent margins and omits a fully transparent
overlay. Every picture is self-contained. One video credit covers video,
overlay, and caption storage. The host composes captions above DVD overlays.
Normal subtitle visibility does not hide forced overlays. `SET_OVERLAY_STATE`
and matching `OVERLAY_STATE` acknowledge caption and subtitle preferences;
they survive route restarts.

## Provenance

CDC transport follows ESP-IDF v5.5.3 `tusb_serial_device`, `esp_tinyusb` 2.2.1
(`components_esp32p4.lock`), and USB CDC PSTN 1.2 clause 6.3.12 for DTR.
Drive USB follows Bulk-Only Transport 1.0 clauses 3.1, 5.1–5.3, 6.3–6.7.
UDF, Program Stream, and IFO/navigation sources are in
`docs/DVD_NAVIGATION.md`; DVD LPCM and AC-3 sources are in
`docs/AUDIO_FORMATS.md`. No DVD, player, or codec implementation source was
inspected.
