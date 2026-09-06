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

The same firmware can run the target kernels against their portable scalar
oracles without input:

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

## Future transports

This test protocol is intentionally separate from the planned DVD host
companion and MMC proxy. Their framing, ownership, and milestone contracts live
in `HOST_COMPANION.md`, `MMC_DESIGN.md`, and `DVD_VIDEO_MVP.md`; extending those
protocols does not change `DVDP4-STREAM/2`.

## Provenance

The transport integration is derived from the public ESP-IDF v5.5.3
`tusb_serial_device` example and the public Espressif `esp_tinyusb` 2.2.1 API
headers resolved by `components_esp32p4.lock`. MPEG-2 parsing and reconstruction
provenance is unchanged and remains recorded in `MPEG2_DECODER_DESIGN.md` and
`MPEG2_REFERENCES.md`; this transport adds no codec tables or bitstream
interpretation.
