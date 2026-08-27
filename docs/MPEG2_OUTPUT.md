# MPEG-2 decoded-picture output

## Normative basis

Picture cadence and exact sequence rate are derived from **ITU-T
Recommendation H.262 (02/2000), second edition**, clauses 6.3.3, 6.3.6, and
6.3.10.
Clause 6.3.3 defines the frame-rate extension ratio. Clause 6.3.10 defines the
progressive-sequence meaning of `repeat_first_field` and `top_field_first`: the
reconstructed progressive frame is output once, twice, or three times.
Clause 6.3.6 defines optional source video format, colour-description, and
intended display rectangle metadata. The decoder validates Tables 6-6 through
6-9 and carries the metadata without applying a colour conversion or crop.

## Event boundary

The elementary decoder emits ordered `VideoEvent` values:

- `FormatChanged` establishes checked layout, aspect ratio, chroma format,
  exact extended frame rate, and any sequence-display metadata;
- `Picture` is emitted in normative presentation order and owns one immutable
  frame handle plus parsed headers, reconstruction diagnostics, and exact
  presentation duration;
- `EndOfSequence` records the elementary-stream boundary.

Repeated presentation never duplicates reconstruction or pixel storage. One
picture event carries a progressive-frame repetition count and a reduced
rational duration in seconds.

Format publication waits through the sequence extension/user-data window so an
optional sequence-display extension is included in the first and only format
event for that sequence. It is still emitted before the first group or picture
is acted on.

The elementary decoder does not create PTS values or use a platform clock.
Future program-stream routing associates PES timestamps with picture start
positions; `player-core` applies those timestamps and cadence to its clock.

## Frame ownership

`FrameStore` separates the write and read phases. `WritableFrame` is uniquely
owned while slices reconstruct the current picture. `freeze` consumes it and
returns a cloneable `SharedFrame` that exposes pixels read-only. Freezing must
retain the original pixel allocation rather than copying it.

This supports multiple owners without changing the codec boundary: the decoder
can retain two I/P anchors while a display or output task holds another
immutable handle. B output is not retained by the decoder. Host storage uses
shared ownership of the original vector. The ESP implementation may use bounded
PSRAM slots whose RAII handles maintain generation and reference counts. Three
slots cover two anchors plus one writable candidate; each distinct queued or
consumer-retained frame requires another slot.
