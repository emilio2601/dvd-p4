# ESP32-P4 live USB streaming

## Scope and transport

The `usb-test` firmware feature incrementally decodes one MPEG-2 video
elementary stream delivered by a host. Decoded frame handles are inspected for
diagnostic counters and immediately dropped, allowing the four-slot PSRAM pool
to recycle pixel storage. The live `STREAM` command never accumulates the
compressed input into a whole-file buffer.

The transport uses the ESP32-P4 USB-OTG device controller through Espressif's
`esp_tinyusb` 2.2.1 component and its default high-speed CDC descriptors. It
enumerates as a virtual serial device (default VID/PID `303a:4001`) whose data
path is backed by USB bulk endpoints. This matches the native USB connector on
the tested board; the separate fixed-function USB Serial/JTAG PHY is not used.

UART0 is the sole firmware log/console destination in this configuration. The
USB interface must remain data-only because arbitrary log text inserted between
elementary-stream bytes would silently corrupt the decode. TinyUSB owns a
bounded 10,000-byte RX FIFO and an 8 KiB endpoint buffer. If decode falls behind
ingress, the device stops accepting OUT data and normal USB bulk flow control
backpressures the host.

## Wire protocol version 2

Commands and responses are printable ASCII lines terminated by LF. A stream
payload is opaque binary and has the exact length declared by its command.

The host may synchronize without changing server state:

```text
host: DVDP4-PING/2\n
esp:  DVDP4-PONG/2\n
```

One decode transaction is:

```text
host: DVDP4-STREAM/2 BYTES\n
esp:  DVDP4-READY/2 bytes=BYTES\n
host: exactly BYTES binary octets
esp:  DVDP4-OK/2 bytes=... frames=... elapsed_us=... input_mib_s=... fps=... checksum=... transport=usb_crc+byte_count\n
```

USB bulk packet CRC and retry provide link-level corruption detection, while
the declared byte count detects a short transaction. Version 2 deliberately
does not serially hash every payload byte on CPU0, because that work directly
reduces sustainable decode throughput. The host waits for `READY` before
transmitting payload bytes, which prevents the line-oriented command reader
from consuming bytes belonging to the payload. Firmware retains version 1 for
diagnostic compatibility when an application-level FNV-1a-64 guard is needed.

The same firmware replaces the retired UART benchmark harness. It can run the
target kernels against their portable scalar oracles without input:

```text
host: DVDP4-SELFTEST/1\n
esp:  DVDP4-SELFTEST-OK/1 motion_cases=... idct_cases=... quantization_cases=... result=exact\n
```

For inputs up to 1 MiB, a buffered benchmark validates FNV-1a-64, runs those
kernel oracles plus a complete scalar-Q15 comparison, warms the production
decoder, and measures only repeated CPU0 decode cycles:

```text
host: DVDP4-BENCH/1 BYTES ITERATIONS FNV1A64\n
esp:  DVDP4-BENCH-READY/1 bytes=BYTES iterations=ITERATIONS\n
host: exactly BYTES binary octets
esp:  DVDP4-BENCH-OK/1 bytes=... iterations=... frames_per_iteration=... decoded_frames=... cycles_per_frame=... fps=... checksum=... fnv1a64=...\n
```

On malformed input, a version-1 checksum mismatch, short, inactive, or disconnected
transfer, allocation failure, or protocol error, the server reports
`DVDP4-ERR/1 ...` when the link still permits it. If decoding fails before the
declared end, the firmware first drains the remaining declared bytes so the next
transaction begins on a command boundary. Disconnecting or leaving the payload
inactive through the firmware's bounded read timeout cancels a sender that
cannot finish its declared payload.

## Timing semantics and current limits

Timing begins after `READY` is sent and ends after elementary-stream EOF is
finalized. It therefore includes USB ingress, backpressure, MPEG-2 decode, and
frame-event accounting. It excludes the host's preliminary digest pass and the
final result transfer. This makes `fps` an end-to-end sustainable throughput
measurement rather than a decoder-only benchmark.

Only the MPEG-2 subset documented in `MPEG2_SUBSET.md` is accepted. The input
is a video elementary stream; program/transport stream and VOB demultiplexing
remain outside the implemented crate graph. Presentation-time pacing is also
out of scope for this sink: with no display or audio consumer, the host sends
as quickly as the USB and decoder permit.

The default TinyUSB CDC descriptors avoid a custom host driver while using the
board's high-speed USB-OTG connection. Sustainable rate still depends on the
board connection, host driver, stream bitrate, and decode load. Use the host
tool's `--min-fps` check on representative content. The protocol and
incremental reader can later move to a vendor-specific bulk interface without
changing the decoder if CDC overhead becomes material.

## Duplex host companion transport

DVD playback will not extend the line-oriented version-2 transaction in place.
It uses a distinct binary session that multiplexes raw MMC requests and
completions, decoded YUV420 frames, canonical PCM chunks, and per-channel flow
control over the same high-speed CDC data path. The host endpoint is one
companion executable; the SCSI proxy is one service within that process.

The semantic message set is:

```text
HELLO          CAPABILITIES
MMC_REQUEST    MMC_DATA       MMC_COMPLETE
VIDEO_FORMAT   VIDEO_FRAME
AUDIO_FORMAT   AUDIO_CHUNK
CREDIT         DISCONTINUITY  END_OF_STREAM  ERROR
```

MMC completion preserves SCSI status, residual length, and raw sense bytes. The
initial state machine allows one command in flight. Drive and audio messages
have priority over video; independent credits bound every receiver queue, and
only late video may be intentionally dropped. `AUDIO_FORMAT` describes decoded
PCM so DVD LPCM and future compressed-audio decoders share the same sink.

The version-1 M0 profile is now frozen below. Only session negotiation and MMC
messages are assigned in this profile. A/V message names above reserve semantic
roles, not numeric kinds or payload layouts; those encodings must be added here
before M2 implementation. Extending the same session requires a negotiated
capability and must not change version-1 M0 bytes.

### M0 frame header

Every integer in the proxy protocol is little-endian. Each frame begins with a
16-byte header:

| Offset | Size | Field | M0 value or constraint |
| ---: | ---: | --- | --- |
| 0 | 4 | magic | ASCII `D4AV` |
| 4 | 1 | version | `1` |
| 5 | 1 | kind | assigned below |
| 6 | 2 | flags | bit 0 is `END`; all others zero |
| 8 | 4 | identifier | zero for session messages; nonzero request ID otherwise |
| 12 | 4 | payload length | at most 16,384 bytes |

The fixed header and declared payload length make CDC read boundaries
irrelevant. A receiver buffers only one bounded payload. Invalid magic,
version, reserved bits or bytes, identifier class, kind, or length is a fatal
session error: discard the connection and begin the next connection at a new
header. There is no in-band scan for magic because payload bytes may contain
that sequence. USB supplies corruption detection and retry.

### M0 messages and limits

Assigned message kinds are `HELLO=01h`, `CAPABILITIES=02h`,
`MMC_REQUEST=10h`, `MMC_DATA=11h`, `MMC_COMPLETE=12h`, and `ERROR=7fh`.
Request IDs are selected by the initiator, are nonzero, and may not be reused
until completion. Version 1 allows only one live request, limits its complete
data phase to 131,072 bytes, and targets LUN zero; the LUN field remains
explicit for forward compatibility.

`HELLO` and `CAPABILITIES` use identifier zero and no flags. Their initial
eight-byte payload contains `max_frame_payload` then `max_mmc_transfer`, both
`u32`. Each side advertises the limits it can accept; the session uses the
smaller values. M0 requires values of at least 16,384 and 131,072 respectively.
Additional capability bytes require a later negotiated version.

`MMC_REQUEST` has a fixed 28-byte payload:

| Offset | Size | Field |
| ---: | ---: | --- |
| 0 | 1 | LUN; zero in M0 |
| 1 | 1 | CDB length, 1 through 16 |
| 2 | 1 | direction: none=0, drive-to-initiator=1, initiator-to-drive=2 |
| 3 | 1 | reserved zero |
| 4 | 4 | total transfer length |
| 8 | 4 | command timeout in milliseconds |
| 12 | 16 | CDB followed by zero padding |

Direction `none` requires transfer length zero; either data direction requires
a nonzero length. A drive-to-initiator request executes immediately. An
initiator-to-drive request enters a receive-data state and executes only after
its final valid data chunk. A zero timeout is invalid. The proxy passes the CDB
through unchanged and does not whitelist opcodes; playback policy constructs
only the commands authorized in `MMC_DESIGN.md`.

`MMC_DATA` begins with a four-byte offset in the command's complete data phase,
followed by at most 16,380 data bytes. Chunks are contiguous, in strictly
increasing offset order, and never exceed the request transfer length. `END`
must be set exactly on the chunk ending at that length. The sender does not emit
zero-length data chunks. For drive-to-initiator data, all chunks precede
`MMC_COMPLETE` even when the command status reports failure.

`MMC_COMPLETE` has a 16-byte prefix followed by raw sense bytes:

| Offset | Size | Field |
| ---: | ---: | --- |
| 0 | 1 | raw SCSI status |
| 1 | 1 | sense length, 0 through 252 |
| 2 | 2 | backend transport/host status, or zero |
| 4 | 2 | backend driver status, or zero |
| 6 | 2 | reserved zero |
| 8 | 4 | residual byte count |
| 12 | 4 | observed duration in milliseconds |
| 16 | variable | raw sense bytes |

Its payload length must equal `16 + sense_length`. `MMC_COMPLETE` is always the
last frame for a request and therefore carries `END`. The proxy reports the
kernel result without mapping sense or status to application errors.

`ERROR` ends either the named request or, with identifier zero, the session.
Its payload begins with a little-endian `u16` error code and a `u16` reserved
zero field; optional remaining UTF-8 text is diagnostic and cannot affect state
or retry decisions. Error codes are: 1 malformed frame, 2 invalid state, 3
unsupported capability, 4 local I/O failure, and 5 timeout.

### M0 state and recovery

On connection, each endpoint accepts only `HELLO`/`CAPABILITIES`. After both
are exchanged, the initiator may send one `MMC_REQUEST`. Depending on direction,
the sender streams contiguous `MMC_DATA`, then the proxy sends exactly one
`MMC_COMPLETE`. No credit message is needed in M0 because there is one bounded
request, each data chunk is consumed before reading the next, and the CDC/USB
bulk endpoint supplies backpressure.

EOF, inactivity timeout, malformed framing, an unexpected ID/kind/offset, or a
second live request tears down the session and abandons the command. A new
connection starts from negotiation and no partial request survives. The proxy
must still complete or cancel its local `SG_IO` operation before reusing its
command storage. A future multiplexed A/V profile adds per-channel credits and
priority without weakening these framing rules.

The portable header, request, completion, and incremental framing codec lives
in `dvd-p4-mmc::wire`. Independent tests pin literal byte layouts, invalid
reserved fields, maximum lengths, and every possible two-chunk split of a
frame. `DVD_VIDEO_MVP.md` owns the end-to-end responsibilities and milestone
order.

## 2026-09-06 board validation

The unified USB test ELF (SHA-256
`9ee781dad681e832279a193204bd462894369e093a8d7375aaf40c7813bd1cc6`)
was flashed to the rev-3.1 board attached to host `k3`. ESP-IDF pins the main
task, including every parser and decode kernel, to CPU0. The default multicore
`esp_tinyusb` configuration pins only its USB device task to CPU1; no decode
work is dispatched there.

The requested 720x480 elementary stream
`Pumas-vs-Cruz-Azul-F93hXNsgD9E-11m50s-14m50s-720x480-mpeg2-main.m2v`
was 202,459,932 bytes with SHA-256
`95448fd5ed0c54e09acaf8d36fa021433a12936384322875dc5069360c7bd157`.
One complete version-2 USB transaction produced:

```text
bytes=202459932 frames=5395 elapsed_us=181144213
input_mib_s=1.066 fps=29.783 checksum=0xa1045667a253cbd7
```

The decoded frame count and retained output checksum matched the independent
host result. A 300-frame prefix also matched checksum
`0xf6744941913db15d` and sustained 28.839 fps. Raw CDC draining measured 9.567
MiB/s, so the endpoint is not the limiting resource on this stream. The
immediately preceding feature-split image measured 30.083 fps on the full
stream; the unified image's decode-only buffered benchmark measured 35.083 fps
while its full end-to-end USB run was 0.62% below the stream's 30000/1001 frame
rate.

The unified target self-test passed 123 motion, 8,707 IDCT, and 3,968 inverse-
quantization cases. Its five-iteration buffered test decoded 65 frames at
11,401,578.815 cycles/frame with output checksum `0x0a1e33358bfa7208` and
input FNV-1a-64 `0xc96a27c9db876b93`.

## Provenance

The transport integration is derived from the public ESP-IDF v5.5.3
`tusb_serial_device` example and the public Espressif `esp_tinyusb` 2.2.1 API
headers resolved by `components_esp32p4.lock`. MPEG-2 parsing and reconstruction
provenance is unchanged and remains recorded in `MPEG2_DECODER_DESIGN.md` and
`MPEG2_REFERENCES.md`; this transport adds no codec tables or bitstream
interpretation.
