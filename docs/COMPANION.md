# Host companion

`dvd-p4-host` supplies drive I/O, clocks, A/V output, and USB CDC recovery
for P4 DVD decoding. `MmcTransport` accesses the drive; `AudioSink` and
`VideoSink` deliver output. `iso:PATH` contains a positive whole number of
2,048-byte sectors. Host and P4 releases must match. See
[navigation](DVD_NAVIGATION.md) for routes and [audio formats](AUDIO_FORMATS.md)
for tracks.

## Wire protocol

`play` uses an ordered byte stream; `serve` uses `mmc::wire` drive RPC.
Header integers are little-endian; CDB/SCSI fields keep their byte order.
The 16-byte header is:

| Offset | Size | Field |
| --- | --- | --- |
| 0 | 4 | magic `D4AV` |
| 4 | 1 | kind |
| 5 | 1 | reserved zero |
| 6 | 2 | END in bit 0; other bits zero |
| 8 | 4 | id: zero for session messages |
| 12 | 4 | payload length, at most 16 KiB |

| Kind | Name | Payload, fields in order |
|---|---|---|
| `01h` | HELLO | From the P4. END set, id zero. 32-byte capability layout below |
| `02h` | CAPABILITIES | END set, id zero. At offsets 0, 4, 8, 12: payload limit, MMC limit, feature bits, audio credit (u32). At 16, 18, 20: video credit, width, height (u16). Initial logical audio track u16 at 22 (1 through 8), meaningful host to P4. One-based title u16 at 24, chapter u16 at 26; meaningful host to P4. Reserved u32 at 28. Required: 16 KiB payload, 128 KiB MMC transfer, MMC/audio/video/clock features, 720x576, nonzero bounded credits. Feature bit 4 selects first-play navigation and menu button input. Bit 8 selects reuse of the immediately prior overlay rectangle |
| `10h` | MMC_REQUEST | END. 28 bytes: LUN u8 (0), CDB length u8 (1–16), direction u8 (0 none, 1 from drive, 2 to drive), reserved u8 zero, transfer length u32 (at most 128 KiB; zero for direction 0, otherwise nonzero), timeout u32 ms (nonzero), zero-padded 16-byte CDB |
| `11h` | MMC_DATA | offset u32, then at most 16,380 bytes |
| `12h` | MMC_COMPLETE | END. 16-byte prefix: SCSI status/sense length u8, host/driver status u16, reserved u16 zero, residual u32, duration u32 ms; at most 252 sense bytes |
| `20h` | AUDIO_CONFIG | 12 bytes: epoch u32 at 0, rate u32 at 4 (44100/48000/96000), channels u8 at 8 (1–8), format u8 at 9 (1 signed 16-bit LE, 2 signed 24-bit LE), reserved u16 zero at 10. Silent output zeros bytes 4–11; audio device and PCM credit stay inactive |
| `21h` | AUDIO_DATA | Epoch, unwrapped 90 kHz PTS, absolute first-sample index, frame count, then `frames × channels × bytes-per-sample` bytes; nonempty, contiguous. 20-bit sources use S24LE with four zero low bits |
| `22h` | AUDIO_END | END, id zero. 12 bytes: epoch u32 at 0, exclusive final sample index u64 at 4. Index must match accepted PCM; later PCM in this epoch fails |
| `30h` | VIDEO_CONFIG | Epoch, visible dimensions, planar YUV420, limited range, colour matrix, frame rate, display aspect |
| `31h` | VIDEO_FRAME | 24-byte timing/packed-length prefix; eight-byte rectangle for overlay flag bit 3; optional 11,520-byte caption snapshot. Absent snapshot clears memories |
| `32h` | VIDEO_DATA | Offset-addressed contiguous visible Y, Cb, Cr chunks; END on the last |
| `33h` | OVERLAY_DATA | VIDEO_FRAME id. Offset u32, contiguous rectangle RGBA; follows final video chunk; END on final overlay chunk |
| `37h` | OVERLAY_REUSE | END. Prior picture id u32; current/prior rectangles must match. Receiver copies prior rectangle bytes. Both peers require capability bit 8 |
| `38h` | OVERLAY_REFRESH | Host to P4. END, id zero, video epoch u32; capability bit 8 required. P4 sends the next active rectangle in full. Stale epoch ignored; future epoch fails |
| `40h` | CREDIT | Receiver returns storage capacity |
| `41h` | CLOCK | Audio epoch, sample rate, rendered sample position, monotonic ns, queued frames, underruns |
| `42h` | END_STREAM | Drains a normal epoch |
| `43h` | VIDEO_CLOCK | Host to P4. END, id zero. 20 bytes: epoch u32 at 0, PTS u64 at 4 (90 kHz), monotonic ns u64 at 12. Supplies time before an audio anchor; pause holds PTS. Stale epoch ignored; future epoch or regression fails |
| `50h` | SELECT_CHAPTER | END set, strictly increasing nonzero request id. Title u16, chapter u16; both one-based |
| `51h` | SELECTION_RESULT | END. Matching id, zero at setup. Epoch u32, title/chapter/count u16, applied u8 (0 rejected, 1 applied), reserved u8 zero. With first-play, count zero identifies a navigator route |
| `52h` | SET_PAUSED | END set, increasing nonzero control id. Current epoch u32, paused u8 (0 resume, 1 pause), three zero bytes |
| `53h` | PAUSE_STATE | Same payload as SET_PAUSED. Matching request id, or zero after epoch configuration |
| `54h` | SELECT_AUDIO | END set, increasing nonzero control id. Logical track u16, one-based |
| `55h` | AUDIO_SELECTION_RESULT | END. Matching id, zero at setup. Epoch u32, track u16, mask u8 (track 1 = bit 0; silent track/mask zero), applied u8 (0 rejected, 1 applied) |
| `56h` | SEEK | END set, increasing nonzero control id. Current epoch u32, four zero bytes, absolute 720 kHz target u64 |
| `57h` | SEEK_RESULT | END set, matching nonzero request id. New epoch u32, four zero bytes, resolved 720 kHz target u64 |
| `5ch` | ACTIVATE_MENU_BUTTON | Host to P4. END set, increasing nonzero control id. One u8 button number (1 through 36); zero selects the authored default. The P4 validates the number against the active NAV button table and runs its command after route decoding ends |
| `5dh` | MENU_WAITING | P4 to host. END set, id zero. Two u8 values: NAV button count (0 through 36) and preferred button (0 through count). The P4 sends it at an indefinite menu still. The host suspends its peer-silence watchdog until a button request or a new video epoch |
| `58h` | SELECT_SUBTITLE | END set, increasing nonzero control id. Logical subtitle track u16, 1 through 32 |
| `59h` | SUBTITLE_SELECTION_RESULT | END. Matching id, zero at setup. Epoch u32, track u16, applied u8, zero u8, mask u32, four zero bytes. Track zero requires mask zero |
| `5ah` | SET_OVERLAY_STATE | END set, nonzero control id. Epoch u32, caption channel u8 (0=off, 1..4=CC1..CC4), normal subtitles u8 (0 or 1), two zero bytes |
| `5bh` | OVERLAY_STATE | END set. Matching control id, or zero after configuration. Same eight-byte payload as SET_OVERLAY_STATE |
| `7fh` | ERROR | END set. code u16, reserved u16, optional UTF-8 text |

PCM is interleaved in FL, FR, FC, LFE, SL, SR order for six channels;
other counts keep wire order. Speaker mapping is a host setting.

MMC and A/V IDs increase separately from 1. One MMC request is live.
Chunks start at offset zero, continue contiguously, and end with END.
MMC writes precede execution; reads precede completion. Read length equals
transfer length minus residual. ERROR codes: 1 malformed frame, 2 invalid
state, 3 unsupported capability, 4 local I/O, 5 timeout. Invalid kind, flags,
reserved fields, ID, state, length, order, or EOF ends the session.

Credit counts reusable audio samples/complete pictures and returns on
consumption/release. Restart advances epoch, flushes state, resets sample
indices. Stale CREDIT/CLOCK is ignored; future epochs fail. PTS/sample
index must agree within 90 ticks. Lost-byte recovery realigns at a header,
refunds skipped video IDs, fills audio gaps with silence. Eight realignments
in two seconds end the session. Bad OVERLAY_REUSE drops the picture;
OVERLAY_REFRESH precedes credit return and requests the next full rectangle.
A blank overlay clears the base.

### Diagnostic stream protocol

`usb-test` uses LF-terminated ASCII on CDC. `DVDP4-PING/2` returns
`DVDP4-PONG/2`. `DVDP4-STREAM/2 BYTES` returns `DVDP4-READY/2 bytes=`;
the host sends the bytes and receives `DVDP4-OK/2` with byte, frame, time,
rate, checksum, and USB CRC fields. `DVDP4-SELFTEST/1` returns
`DVDP4-SELFTEST-OK/1` with exact motion, IDCT, and quantization counts.
`DVDP4-BENCH/1 BYTES ITERATIONS FNV1A64` returns BENCH-READY, then BENCH-OK
with cycles, frames, rate, and checksum. Failure returns `DVDP4-ERR/1`.
STREAM measures ingress, backpressure, decode; `--min-fps` checks rate.
BENCH times CPU0 with at most 1 MiB. Input is an MPEG-2
[elementary stream](MPEG2.md).

## MMC and host backends

`dvd-p4-mmc` uses `no_std` for CDBs, completions, drive probes, and
2,048-byte reads. Commands: INQUIRY, TEST UNIT READY, REQUEST SENSE, READ
CAPACITY, READ (12). `MmcTransport` allows one live call with CDBs up to
16 bytes. Probe permits four consecutive UNIT ATTENTION reports, then
requires type 5, removable media, 2,048-byte blocks. Reads use at most
32 sectors (64 KiB), below Linux usb-storage's 240-sector limit. Nonzero
or invalid residual fails I/O. Host sends MMC_DATA, then MMC_COMPLETE.

| Source and edition | Clauses |
| --- | --- |
| [MMC-6](https://www.t10.org/members/w_mmc6.htm), INCITS 468-2010, T10/1836-D rev 2g (2009-12-11) | 3.1.1–3.1.2, 3.8, 5.3.3, 6.8, 6.15.2–6.15.3, 6.18, 6.30, 6.44 |
| [SPC-3](https://www.t10.org/drafts.htm), INCITS 408-2005, T10/1416-D rev 23 (2005-05-04) | 4.5.3, 4.5.6, 6.4, 6.27, 6.33 |
| SAM-5, INCITS 515-2016, T10/2104-D rev 21 (2015-07-22) | 5.3; GOOD (`00h`) is success |

TTY uses CDC ACM; `usb[:VVVV:PPPP[:SERIAL]]` uses `nusb` and needs Linux
`/dev/bus/usb` permission. Drives use SG v3 (`/dev/sg*`, `/dev/sr*`) or
BSG v4 (`/dev/bsg/*`). UAPI layouts follow Linux 6.18
[`include/uapi/scsi/sg.h` and `include/uapi/linux/bsg.h`](https://github.com/torvalds/linux/blob/v6.18/).
The backend checks sense length, status, and residual. macOS uses IOKit;
`iso:PATH` emulates read-only MMC.

## Runtime and output

One reader accepts frames, one writer sends, one worker runs SCSI.
Rendered audio times video; silent routes use a pause-aware video clock.
Underruns hold media time. Video timing covers queue/display. Session
limits: 15 seconds of media silence, 10 seconds awaiting an owed frame,
eight resynchronizations in ten seconds. Recovery resets parsers/codecs at
the next sequence header. Fatal errors end the DTR generation; P4 drains
CDC FIFOs before HELLO.

One control request can be pending. Rejection keeps route/epoch. Restart
completes live MMC, cancels decode/queues, reports new A/V setup. Pause
keeps queues/epoch; paused seek can show one preview. Track changes use a
fresh host clock's played position. AUDIO_END gives the exclusive final
sample. After drain, VIDEO_CLOCK uses a pause-aware monotonic clock.
[Testing](TESTING.md) covers final-sample credit.

Caption snapshots hold CC1–CC4, 480 cells each: Unicode scalar u32 LE,
colour u8 (0–6), underline/italics/flash bits u8. NUL is transparent.
The 11,520 bytes follow VIDEO_FRAME metadata/rectangle. Absent snapshots
or new epochs clear memories; channel selection persists. P4 processes
commands before output; picture drops keep caption state. C or `cc 0..4`
selects the channel.

VIDEO_FRAME bit 3 declares an overlay, bit 4 forced display. The rectangle
has four LE u16 fields (x, y, width, height) within the frame. OVERLAY_DATA
holds straight-alpha RGBA (`width*height*4`), cropped at transparent edges.
One video credit covers pixels, captions, overlay. Captions render above
DVD overlays; forced overlays stay visible with normal subtitles hidden.
SET_OVERLAY_STATE/OVERLAY_STATE keep preferences across restarts.

## P4 status and provenance

Physical LPCM checks covered pause, seek, selection rejection, and title
end. P4 menus accept default or numbered buttons. Generated AC-3, silent, caption, and subtitle routes have host/board
checks. [Testing](TESTING.md) covers early-audio-end credit. AC-3 starvation
and upstream framing need further checks.

CDC follows ESP-IDF v6.1 `tusb_serial_device`, pinned `esp_tinyusb` 2.2.1
(`platform/esp32p4/components_esp32p4.lock`), and USB CDC PSTN 1.2
clause 6.3.12 for DTR. DVD sources are in [navigation](DVD_NAVIGATION.md),
and codec sources in [audio formats](AUDIO_FORMATS.md).
