# Host companion

`dvd-p4-host` links the ESP32-P4 to a drive and A/V devices over USB CDC.
P4 interprets and decodes DVD data; the host handles I/O, clocks, output,
and link recovery. `MmcTransport` accesses the drive; `AudioSink` and
`VideoSink` deliver output. `iso:PATH` uses the same P4 path and contains a
positive whole number of 2,048-byte sectors. Host and P4 releases must
match because playback frames have no version field. Routes and tracks are
in [navigation](DVD_NAVIGATION.md)
and [audio formats](AUDIO_FORMATS.md).

## Wire protocol

The `play` link is an ordered byte stream. `serve` uses the `mmc::wire`
drive-RPC profile. Header integers are little-endian; CDB and SCSI fields
retain their byte order.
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
| `10h` | MMC_REQUEST | END set. 28 bytes: LUN u8 (only 0), CDB length u8 (1 to 16), direction u8 (0 none, 1 from drive, 2 to drive), reserved u8, transfer length u32 (at most 128 KiB, 0 for none, else nonzero), timeout u32 ms (nonzero), CDB 16 bytes zero-padded |
| `11h` | MMC_DATA | offset u32, then at most 16,380 bytes |
| `12h` | MMC_COMPLETE | END set. 16-byte prefix: SCSI status u8, sense length u8, host status u16, driver status u16, reserved u16, residual u32, duration u32 ms. Then at most 252 sense bytes |
| `20h` | AUDIO_CONFIG | Epoch u32 at 0. For PCM: sample rate u32 at 4 (48000), channels u8 at 8 (2), sample format u8 at 9 (1 for signed little-endian 16-bit), reserved u16 at 10 (zero). For silent output: all eight bytes after the epoch are zero. Silent output opens no audio device and grants no PCM credit. Total 12 bytes |
| `21h` | AUDIO_DATA | Epoch, unwrapped 90 kHz PTS, absolute first-sample index, frame count, exactly 4 bytes per frame. Nonempty, contiguous |
| `22h` | AUDIO_END | END set, id zero. Epoch u32 at 0 and exclusive final sample index u64 at 4. Total 12 bytes. The index must match accepted PCM. Later PCM in this epoch is rejected |
| `30h` | VIDEO_CONFIG | Epoch, visible dimensions, planar YUV420, limited range, colour matrix, frame rate, display aspect |
| `31h` | VIDEO_FRAME | 24-byte timing and packed-length prefix. Eight-byte rectangle follows when overlay flag bit 3 is set. Optional 11,520-byte complete caption snapshot follows. No snapshot means blank caption memories |
| `32h` | VIDEO_DATA | Offset-addressed contiguous chunks: Y, Cb, Cr. END only on the last chunk. No coded padding |
| `33h` | OVERLAY_DATA | Same frame id as VIDEO_FRAME. Offset u32, then contiguous rectangle RGBA bytes. Starts after final video data chunk; END only on final overlay chunk |
| `37h` | OVERLAY_REUSE | END set. One u32 is the immediately prior picture id. The current picture rectangle must equal the prior picture rectangle. The receiver copies the prior picture rectangle bytes. This kind is valid only when both peers set capability bit 8 |
| `38h` | OVERLAY_REFRESH | Host to P4. END set, id zero. Video epoch u32. Requires capability bit 8. The P4 sends the next active overlay rectangle in full. A stale epoch is ignored; a future epoch is an error |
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
| `5ch` | ACTIVATE_MENU_BUTTON | Host to P4. END set, increasing nonzero control id. One u8 button number (1 through 36); zero selects the authored default. The P4 validates the number against the active NAV button table and runs its command after route decoding ends |
| `5dh` | MENU_WAITING | P4 to host. END set, id zero. Two u8 values: NAV button count (0 through 36) and preferred button (0 through count). The P4 sends it at an indefinite menu still. The host suspends its peer-silence watchdog until a button request or a new video epoch |
| `58h` | SELECT_SUBTITLE | END set, increasing nonzero control id. Logical subtitle track u16, 1 through 32 |
| `59h` | SUBTITLE_SELECTION_RESULT | END set. Matching id, or zero after configuration. Epoch u32, track u16, applied u8, zero u8, supported-track mask u32, four zero bytes. Track zero requires an empty mask |
| `5ah` | SET_OVERLAY_STATE | END set, nonzero control id. Epoch u32, caption channel u8 (0=off, 1..4=CC1..CC4), normal subtitles u8 (0 or 1), two zero bytes |
| `5bh` | OVERLAY_STATE | END set. Matching control id, or zero after configuration. Same eight-byte payload as SET_OVERLAY_STATE |
| `7fh` | ERROR | END set. code u16, reserved u16, optional UTF-8 text |

MMC and A/V use separate increasing nonzero IDs. One MMC request is live.
Chunks are contiguous from offset zero; END marks the last. MMC writes
precede execution, and reads precede completion. Read length is transfer
length minus residual. ERROR codes: 1 malformed frame, 2 invalid state,
3 unsupported capability, 4 local I/O, 5 timeout. Invalid kind, flags,
reserved fields, ID, state, length, order, or EOF ends the session.

Credit counts reusable audio samples and complete pictures. It returns on
consumption or release. An A/V restart advances the epoch, flushes state,
and resets sample indices. Stale CREDIT/CLOCK frames are ignored; future
epochs fail. PTS and sample index agree within 90 ticks. After a lost byte,
the host realigns at a header, refunds skipped video IDs, and fills skipped
audio with silence. Eight realignments in two seconds end the session. An
invalid OVERLAY_REUSE base drops the picture. The host requests
OVERLAY_REFRESH before returning credit; P4 sends the next active rectangle
in full. A blank overlay clears the base.

### Diagnostic stream protocol

`usb-test` uses LF-terminated ASCII on CDC. `DVDP4-PING/2` returns
`DVDP4-PONG/2`. `DVDP4-STREAM/2 BYTES` returns `DVDP4-READY/2 bytes=`;
the host sends the bytes and receives `DVDP4-OK/2` with byte, frame, time,
rate, checksum, and USB CRC fields. `DVDP4-SELFTEST/1` returns
`DVDP4-SELFTEST-OK/1` with exact motion, IDCT, and quantization counts.
`DVDP4-BENCH/1 BYTES ITERATIONS FNV1A64` returns BENCH-READY, then BENCH-OK
with cycles, frames, rate, and checksum. Failure returns `DVDP4-ERR/1`.
STREAM covers ingress, backpressure, and decode; `--min-fps` checks its
rate. BENCH accepts at most 1 MiB and times CPU0. Input is an MPEG-2
[elementary stream](MPEG2.md).

## MMC and host backends

`dvd-p4-mmc` is `no_std`. It builds CDBs, passes completions, probes
read-only drives, and reads 2,048-byte blocks. It supports INQUIRY, TEST
UNIT READY, REQUEST SENSE, READ CAPACITY, and READ (12); `MmcTransport`
passes CDBs up to 16 bytes. One call is outstanding. Probe accepts four
consecutive UNIT ATTENTION reports, then requires type 5, removable media,
and 2,048-byte blocks. Reads use at most 32 sectors (64 KiB), below the
Linux usb-storage 240-sector limit. A nonzero or invalid residual is an
I/O error. The host sends MMC_DATA chunks, then one MMC_COMPLETE.

| Source and edition | Clauses |
| --- | --- |
| [MMC-6](https://www.t10.org/members/w_mmc6.htm), INCITS 468-2010, T10/1836-D rev 2g (2009-12-11) | 3.1.1–3.1.2, 3.8, 5.3.3, 6.8, 6.15.2–6.15.3, 6.18, 6.30, 6.44 |
| [SPC-3](https://www.t10.org/drafts.htm), INCITS 408-2005, T10/1416-D rev 23 (2005-05-04) | 4.5.3, 4.5.6, 6.4, 6.27, 6.33 |
| SAM-5, INCITS 515-2016, T10/2104-D rev 21 (2015-07-22) | 5.3; GOOD (`00h`) is success |

A tty path uses CDC ACM; `usb[:VVVV:PPPP[:SERIAL]]` uses `nusb`. Linux
needs `/dev/bus/usb` permission. Drive paths use SG v3 for `/dev/sg*` and
`/dev/sr*`, BSG v4 for `/dev/bsg/*`. UAPI layouts are Linux 6.18
[`include/uapi/scsi/sg.h` and `include/uapi/linux/bsg.h`](https://github.com/torvalds/linux/blob/v6.18/).
The backend checks sense length, status, and residual. macOS uses IOKit;
`iso:PATH` emulates read-only MMC.

## Runtime and output

One reader accepts frames, one writer sends, and one worker runs SCSI.
Rendered audio controls video; a silent route uses a pause-aware video
clock. An underrun holds media time. Video is timed at queue and display.
The session ends after 15 seconds without media or 10 seconds awaiting an
owed frame. Eight resynchronizations in ten seconds end playback; recovery
resets parsers and codecs at the next sequence header. Fatal errors end the
DTR generation; P4 drains CDC FIFOs before the next HELLO.

One control request can be pending. Rejection keeps route and epoch. A
restart completes live MMC, cancels old decode and queues, then reports new
A/V configuration. Pause keeps queues and epoch; paused seek can show one
preview. Track changes use the played position from a fresh host clock.
AUDIO_END names the exclusive final sample. After drain, VIDEO_CLOCK uses
a pause-aware monotonic clock. [Testing](TESTING.md) covers final-sample
credit handling.

A caption snapshot contains CC1–CC4 with 480 cells each: Unicode scalar u32
LE, colour u8 (0–6), and underline/italics/flash bits in one u8. NUL is
transparent. The 11,520-byte snapshot follows VIDEO_FRAME metadata and
rectangle. Absence or a new epoch clears memories; the selected channel
persists. P4 processes commands before output, so picture drops retain
caption state. C or `cc 0..4` selects the channel.

VIDEO_FRAME bit 3 declares an overlay; bit 4 marks forced display. Its
rectangle is four LE u16 values (x, y, width, height) within the frame.
OVERLAY_DATA carries straight-alpha RGBA (`width*height*4`) and final END.
The sender crops transparent edges. One video credit covers pixels,
captions, and overlay. Captions appear above DVD overlays; forced overlays
remain visible when normal subtitles are hidden. SET_OVERLAY_STATE and
OVERLAY_STATE carry preferences across restarts.

## P4 status and provenance

The P4 engine owns routes and decode; its adapter owns USB framing and
credits. Physical LPCM checks covered pause, seek, selection rejection, and
title end. Generated AC-3, silent, caption, and subtitle routes have host
and board checks. P4 menus accept default or numbered buttons. Open cases
include AC-3 starvation, upstream framing, and early-audio-end credit.

CDC follows ESP-IDF v6.1 `tusb_serial_device`, pinned `esp_tinyusb` 2.2.1
(`platform/esp32p4/components_esp32p4.lock`), and USB CDC PSTN 1.2
clause 6.3.12 for DTR. DVD sources are in [navigation](DVD_NAVIGATION.md),
and codec sources in [audio formats](AUDIO_FORMATS.md).
