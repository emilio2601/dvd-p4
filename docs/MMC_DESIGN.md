# MMC drive boundary

## Scope

The `dvd-p4-mmc` crate is the portable, `no_std` boundary between the DVD media
pipeline and either the host companion's SCSI service or a future ESP32-P4 USB-host
backend. It owns command construction, raw completion values, the M0 proxy wire
codec, drive probing, and checked 2048-byte block reads. It does not own file or
USB I/O, device discovery, threads, allocation, retry delays, or logging.

The first subset is intentionally read-only:

- INQUIRY;
- TEST UNIT READY and fixed-format sense needed to clear unit attention;
- REQUEST SENSE for transport backends that do not return automatic sense;
- READ CAPACITY; and
- bounded READ (12).

The transport trait accepts any command descriptor block up to 16 bytes so a
later milestone does not need to change the media-facing interface when more
MMC commands are added. The host companion must not reinterpret status or sense
data.

## Normative basis and clause map

Command and response fields are independently implemented from **INCITS
468-2010, SCSI Multi-Media Commands - 6 (MMC-6), T10/1836-D revision 2g,
11 December 2009**:

- clause 3.8: multi-byte CDB and response fields use big-endian byte order;
- clauses 5.3.3 and 6.8: the Core feature requires INQUIRY and an MMC drive has
  at least 36 bytes of standard inquiry data;
- clause 6.15, especially 6.15.2 and 6.15.3: READ (12) CDB fields, contiguous
  transfer length, and the 2048-byte logical-block requirement;
- clause 6.18: READ CAPACITY CDB and eight-byte response, including the last
  addressable DVD block and 2048-byte block length;
- clause 6.30 and clauses 3.1.1 through 3.1.2: REQUEST SENSE and the MMC
  fixed-format sense convention; and
- clause 6.44: TEST UNIT READY behavior.

The published standard is identified by the
[T10 MMC-6 project record](https://www.t10.org/members/w_mmc6.htm). The
implementation uses only the read-only commands above and does not include
restricted DVD physical-format or content-protection material.

The common six-byte commands and sense layout use **INCITS 408-2005, SCSI
Primary Commands - 3 (SPC-3), T10/1416-D revision 23, 4 May 2005**, clauses
4.5.3 and 4.5.6 (fixed-format sense and sense keys), 6.4 (INQUIRY CDB), 6.27
(REQUEST SENSE CDB), and 6.33 (TEST UNIT READY CDB). MMC-6 clauses 6.8, 6.30,
and 6.44 apply those commands to multi-media drives. The document identity is
recorded by the [T10 working-drafts index](https://www.t10.org/drafts.htm).

Raw SCSI status interpretation follows **INCITS 515-2016, SCSI Architecture
Model - 5 (SAM-5), T10/2104-D revision 21, 22 July 2015**, clause 5.3. The
portable layer treats GOOD (`00h`) as success and otherwise retains the status
and sense for its caller. The published document identity is recorded by the
[T10 working-drafts index](https://www.t10.org/drafts.htm).

The future direct USB backend is governed independently by **USB Mass Storage
Class - Bulk-Only Transport, revision 1.0 (1999 publication)**:

- clauses 3.1 through 3.4: reset, LUN discovery, packet order, and one-command
  queueing;
- clauses 5.1 and 5.2: CBW and CSW layouts;
- clauses 5.3.3 through 5.3.4: status validation and reset recovery; and
- clause 6: host/device data-phase cases.

The official publication is the
[USB-IF Bulk-Only Transport specification](https://www.usb.org/sites/default/files/usbmassbulk_10.pdf).
Those clauses authorize a future `UsbBotMmcTransport`; they are not yet an
implemented backend.

Linux SCSI passthrough is specified in `HOST_COMPANION.md`. The first backend
uses Linux 6.18 BSG v4 and `sg_io_v4`; generic Linux support may also select SG
v3 and `sg_io_hdr`. The current result shape preserves device status,
transport/host status, driver status, nonnegative residual length, duration,
and written sense bytes. Either adapter must reject a negative or over-request
residual as a local I/O failure rather than encode it as a length.

## Portable request and completion contract

`MmcTransport::execute` receives an owned CDB, direction, exact transfer length,
and timeout plus a caller-owned data buffer of that exact length. One call is
outstanding per transport instance. A backend error means no trustworthy MMC
completion exists. Otherwise the return value preserves the raw SCSI, host,
and driver statuses, residual count, duration, and sense bytes.

For a USB bulk-only implementation, a failed CSW must be followed by REQUEST
SENSE inside the backend so every implementation satisfies the same completion
contract. Transport reset recovery also remains inside that backend.

`DvdMmcDevice::probe` performs standard inquiry, accepts up to four consecutive
fixed-format UNIT ATTENTION reports while issuing TEST UNIT READY, and reads
capacity. It exposes a `BlockDevice` only if the peripheral type is 5, media is
reported removable, and the block length is exactly 2048 bytes. It chunks reads
at 32 sectors (64 KiB), which stays below the 240-sector bulk-only transfer
limit Linux usb-storage imposes, checks the probed range before issuing a
command, and
rejects status failure or any nonzero residual rather than returning partial
data.

The bounded unit-attention loop prevents an absent or changing medium from
becoming an unbounded portable busy loop. Platform policy owns any later delay
and retry.

## Frozen M0 drive-RPC profile

M0 uses an ordered byte stream; USB packet boundaries have no meaning. Every
integer below is little-endian even though integer fields inside an MMC CDB or
response retain their specification-defined big-endian order. A frame begins
with this 16-byte header:

```text
offset  size  field
0       4     magic = "D4AV"
4       1     version = 1
5       1     kind
6       2     flags; bit 0 is END, all other bits are zero
8       4     request id; zero only for session messages
12      4     payload length; at most 16 KiB
```

The P4 initiator sends `HELLO` (`kind=01h`, id and flags zero) with an
eight-byte payload containing `max_frame_payload` and `max_mmc_transfer`. The
host responder returns `CAPABILITIES` (`kind=02h`) with the same layout. The M0
profile requires 16 KiB frame payloads and a 128 KiB MMC data phase. No command
may begin until this exchange completes.

`MMC_REQUEST` (`kind=10h`, END set) has a fixed 28-byte payload: LUN, CDB
length, direction (`0` none, `1` from drive, `2` to drive), one reserved byte,
transfer length, timeout in milliseconds, and a 16-byte zero-padded CDB. M0
accepts only LUN zero, nonempty CDBs of at most 16 bytes, nonzero timeouts, and
transfer lengths of at most 128 KiB. A no-data command has a zero transfer
length; either data direction has a nonzero transfer length.

`MMC_DATA` (`kind=11h`) starts with a four-byte offset followed by at most
16,380 bytes. Chunks are nonempty and contiguous from offset zero. END is set
only on the last nonempty chunk. A transfer with no valid bytes has no data
frame. For a write, all requested bytes arrive before execution. For a read,
all bytes returned by the backend arrive before completion.

`MMC_COMPLETE` (`kind=12h`, END set) contains SCSI status, sense length, host
status, driver status, two reserved bytes, residual, duration in milliseconds,
then the exact sense bytes. Its fixed prefix is 16 bytes and sense is limited to
252 bytes. Read data length must equal request length minus residual. The proxy
does not translate a non-GOOD status or sense data.

`ERROR` (`kind=7fh`, END set) contains a two-byte code, two reserved bytes, and
optional UTF-8 diagnostic text. Codes are malformed frame (1), invalid state
(2), unsupported capability (3), local I/O failure (4), and timeout (5). A
framing error, unexpected identifier, noncontiguous data, premature EOF, or
message in the wrong state is fatal to the session. A backend failure that
cannot produce a trustworthy completion returns local-I/O ERROR and tears down
the session. Exactly one request is live, so request identifiers are sufficient
to reject stale or cross-request data without reordering.

## Independent tests

Command tests transcribe only the fields used by the subset and assert exact
bytes, including SCSI big-endian values. Fake transports independently script
inquiry, unit-attention, capacity, status, residual, and read results. Wire tests
assert literal header bytes and feed every split of a frame through the
incremental decoder; fixtures do not call production encoders to form expected
command bytes.
