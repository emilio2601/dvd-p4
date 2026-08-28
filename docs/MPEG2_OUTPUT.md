# MPEG-2 decoded-frame output

## Normative basis

Picture cadence and exact sequence rate are derived from **ITU-T
Recommendation H.262 (02/2000), second edition**, clauses 6.2.2, 6.3.3, 6.3.6,
6.3.10, 7.1, 7.12, and 8.2.1, plus Tables 8-5 and 8-7.
Clause 6.3.3 defines the frame-rate extension ratio. Clause 6.3.10 defines the
meaning of `repeat_first_field` and `top_field_first` for progressive and
interlaced sequences. Clause 7.12 requires output fields to alternate after
presentation reordering. Clause 8.2.1 constrains repetition by sequence scan,
rate, dimensions, and picture coding type.
Because Main Level admits at most 30 Hz while Table 8-7 permits repetition in
a progressive sequence only at 60000/1001 or 60 Hz, every accepted progressive
sequence picture has a one-frame cadence. Interlaced sequences may use the
Table 8-7 field repetition cases documented in
`docs/MPEG2_INTERLACED_FRAME_PICTURES.md`.
Clause 6.3.6 defines optional source video format, colour-description, and
intended display rectangle metadata. The decoder validates Tables 6-6 through
6-9 and carries the metadata without applying a colour conversion or crop.

## Event boundary

The elementary decoder emits ordered `VideoEvent` values:

- `FormatChanged` establishes checked layout, aspect ratio, chroma format,
  exact extended frame rate, and any sequence-display metadata;
- `Frame` is emitted in normative presentation order and owns one immutable
  frame handle plus parsed headers, reconstruction diagnostics, and exact
  presentation duration;
- `StreamEnded { position, reason }` records the elementary-stream boundary.
  `reason` is `SequenceEndCode` for an explicit `sequence_end_code` and
  `CleanEof` for EOF following a completely decoded frame; clean EOF's position
  is the byte immediately after the input.

`Mpeg2Decoder::step` returns at most one event together with the exact consumed
input prefix. `NeedInput` requests more bytes. `NeedFrame` reports temporary
frame-pool pressure while retaining the validated pending picture; retrying it
consumes no additional input until storage becomes available. `finish_step`
drains final events one at a time before returning `Finished`.

H.262 clause 6.2.2 includes `sequence_end_code` in normative video-sequence
syntax. As an interoperability policy, the decoder also accepts a container or
recording boundary that ends immediately after a complete coded picture. This
does not conceal damaged syntax: EOF inside a start-code prefix, header, slice,
or picture coverage remains an exact error and the partial candidate remains
private.

Repeated presentation never duplicates reconstruction or pixel storage. One
frame event carries either a progressive-frame count or an interlaced field
pattern, plus a reduced rational duration in seconds. Interlaced cadence is
checked in presentation order, including across delayed anchors and immediate
B-picture output. Deinterlacing, bobbing, and weaving remain consumer policy.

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
