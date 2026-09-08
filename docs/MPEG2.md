# MPEG-2 decoder

The `mpeg2` crate decodes MPEG-2 Main Profile at Main Level 4:2:0 video. The
accepted and rejected syntax subsets are listed in `docs/ARCHITECTURE.md`. No
existing DVD, player, or codec source was inspected.

## Normative basis

**ITU-T Recommendation H.262 (02/2000), second edition**, *Information
technology - Generic coding of moving pictures and associated audio
information: Video*, identical to ISO/IEC 13818-2:2000.

- Publisher record: <https://www.itu.int/rec/T-REC-H.262-200002-S/en>
- Catalogue record: <https://handle.itu.int/11.1002/1000/5143>
- Approval date: 2000-02-17
- Reviewed English PDF SHA-256:
  `3d38fcd0096da6d27b4c63f3483cc65e55bbd61e254c9213fccf8f0d2df23617`
- Not checked in.

Annexes A and B are normative. Annex E is informative, and clause 8 takes
precedence. Clause 3.24 defines a coded picture. The cross reference in 3.97 to
3.21 is an editorial error.

| Area | H.262 (02/2000) clauses, figures, tables |
| --- | --- |
| Start codes and headers | 6.2.1, Table 6-1; 6.2.2; 6.2.2.1; 6.2.2.3; 6.2.2.4; 6.2.2.6; 6.2.3; 6.3.2; 6.3.3; 6.3.5; 6.3.6; 6.3.8–6.3.10; Tables 6-2, 6-6–6-9, 6-11–6-14 |
| Picture metadata extensions | 6.2.2.2.1, 6.2.3.3, 6.2.3.6–6.2.3.7.2; 6.3.1, 6.3.12, 6.3.15, 6.3.19–6.3.20; Table 6-2 |
| Quantizer matrices | 6.2.2.1; 6.2.3.2; 6.3.3; 6.3.11; 7.3.1; 7.4.1–7.4.5; Figure 7-2; Tables 7-4–7-6; Annex E Table E.9 |
| Slices and streaming | 5.2.2–5.2.3; 6.1.1.4; 6.1.2–6.1.2.2; 6.2.3.7; 6.2.4–6.2.6; 6.3.16–6.3.18; 7.1–7.6, 7.2.1; Table 8-5; Annex B Tables B.1, B.2, B.12–B.14, B.16 |
| Blocks and inverse quantization | 4.1; 6.2.6; 6.3.10, 6.3.11, 6.3.18; 7.2.1, 7.2.2–7.3; 7.4.1–7.4.5; Tables 6-13, 7-1–7-6; Figures 7-2–7-4; Annex B Tables B.12–B.16 |
| Inverse DCT | 7.5; Annex A; IEEE Std 1180-1990 |
| Intra placement | 6.1.3; 6.3.17; Figure 6-10; 7.6, 7.6.8 |
| Predicted and interlaced frames | 4.1; 6.1.1.1–6.1.1.4, 6.1.1.11; 6.1.2, 6.1.3; 6.2.3–6.2.6, 6.2.3.1, 6.2.5.2.1; 6.3.3, 6.3.8–6.3.11, 6.3.17, 6.3.18; 7.1, 7.2–7.6.8, 7.2.1, 7.6.3.1, 7.6.3.3, 7.6.3.4, 7.6.3.9, 7.12; clause 8, 8.2.1; Figures 6-10, 6-13, 6-14, 7-11; Tables 6-13, 6-17, 6-19, 7-7–7-14, 8-5, 8-7; Annex B Tables B.1, B.3, B.4, B.9–B.11, B.14; Annex E Table E.8 |
| Field pictures | 3.20–3.24, 3.26, 3.45, 3.54, 3.57, 3.64, 3.67, 3.74, 3.90, 3.95, 3.108–3.111, 3.118, 3.131; 6.1.1.1, 6.1.1.3–6.1.1.8, 6.1.1.11, 6.1.2, 6.1.3; 6.2.2–6.2.5.2; 6.3.3, 6.3.9, 6.3.10, 6.3.16–6.3.17.3; 7.1, 7.6.1, 7.6.2, 7.6.3.5–7.6.3.9, 7.6.4–7.6.7.4; 7.12; clause 8; Annex C clause C.7; Tables 6-14, 6-17, 6-18, 7-10–7-14, 8-5; Annex B Tables B.2–B.4, B.10, B.11; Annex E Tables E.8, E.15, E.16 |
| Output and reordering | 6.1.1.11, 6.2.2, 6.3.3, 6.3.6, 6.3.10, 7.1, 7.12, 8.2.1; Figure 7-11; Tables 8-5, 8-7 |
| Visible 4:2:0 traversal | 6.1.1.2; 6.1.1.8; 6.1.3. SHA-256 follows NIST FIPS 180-4 |
| Profile and level | Clause 8, Tables 8-1–8-3, 8-5, 8-8; Annex E, Table E-23 |
| Decoder subset | Annex A plus the limits in `docs/ARCHITECTURE.md` |

## Streaming and transaction boundary

The decoder consumes arbitrary byte chunks and reports the exact consumed
prefix. Each `step` returns at most one `VideoEvent`, `NeedInput`, or
`NeedFrame`. On a frame shortage it consumes no input until allocation
succeeds. `finish_step` drains final events one at a time, then reports
completion.

A slice ends when the next 23 bits are zero. `next_start_code()` requires zero
alignment bits and permits extra zero bytes. Each slice starts at the next
uncovered macroblock and covers one contiguous raster-ordered interval, or
publication fails. Table 8-5 requires every macroblock inside a slice. Each
macroblock is parsed into draft state and validated before commit. A failed
candidate is discarded. A picture completes at the next non-slice start code,
or at clean EOF after complete final-slice syntax and coverage. Clean EOF there
is an implicit sequence end. EOF anywhere else is an error.

## Quantization and coefficients

A transmitted quantizer matrix contains exactly 64 nonzero bytes in default
zigzag order, and the first intra value must be eight. A sequence header resets
both matrices. A picture-level update persists until replaced or reset.
Separate chroma downloads are malformed for 4:2:0 streams.

The picture coding extension selects the linear or Table 7-6 nonlinear mapping
for each nonzero five-bit `quantiser_scale_code`. `intra_dc_precision` alone
controls intra DC reconstruction. Slice entry resets the three DC predictors to
`2^(7 + intra_dc_precision)`. Non-intra blocks use the `dct_coeff_first` rule,
then `dct_coeff_next`. Inverse quantization truncates toward zero, saturates to
`[-2048, 2047]`, and applies coefficient-63 mismatch control. Non-intra AC
reconstruction is `(2*q + sign(q)) * weight * scale / 32`.

## Inverse DCT

For `N = 8` the basis is `B[x][u] = C(u) * cos((2*x + 1)*u*pi/16)` with
`C(0) = 1/sqrt(2)` and all other `C(u) = 1`. The unrounded result is `1/4`
times the sum of `F[v][u] * B[x][u] * B[y][v]` over all `u` and `v`.

The reference kernel rounds each basis entry to a signed Q22 integer. The
horizontal pass keeps one Q22 factor and the vertical pass keeps both, with no
intermediate rounding. The signed Q44 accumulator is divided by `4 * 2^44`,
half values away from zero, then saturated to `[-256, 255]`. Each Q22 basis row
has an absolute sum of 22,161,411. With coefficients in `[-2048, 2047]` the
accumulator bound is `2048 * 22,161,411^2 = 1,005,830,425,622,366,208`. This
plus the rounding offset fits `i64`. The scalar kernel uses the basis symmetry
`B[7-x][u] = (-1)^u * B[x][u]`: it forms each mirrored output pair as
`even + odd` and `even - odd` with the accumulator order unchanged.

The decoder accepts an `InverseDctKernel` policy. The default portable scalar
kernel is the correctness oracle. Platform kernels live outside the `no_std`
crate and must produce the same 64 samples for every block. The ESP32-P4 PIE
kernel is in `platform/esp32p4/README.md`.

An opt-in Q15 reference targets an eight-lane signed 16-bit implementation. The
horizontal pass shifts by 14 with nearest rounding to a Q1 signed 16-bit
intermediate. The vertical pass shifts by 18. Both shifts round half values
away from zero, and the result is saturated to `[-256, 255]`. The largest Q15
basis-row absolute sum is 173,136. The horizontal accumulator magnitude is at
most `2048 * 173,136 = 354,582,528`, and after the shift at most 21,642, an
`i16` value. The vertical accumulator magnitude is at most
`21,642 * 173,136 = 3,747,009,312`, so a SIMD kernel uses 64-bit accumulator
lanes. Tests derive the Q15 table from the real-number formula and compare
1,024 dense pseudorandom blocks with peak error at most one.

## Intra placement

A 4:2:0 macroblock is four luma blocks in 2-by-2 raster order, then Cb and Cr.
At macroblock row `r` and column `c`, luma blocks begin at `(16c,16r)`,
`(16c+8,16r)`, `(16c,16r+8)`, and `(16c+8,16r+8)`. Chroma blocks begin at
`(8c,8r)`. Intra output adds the result to a zero prediction and saturates to
`[0,255]` with no 128-level shift. Frame DCT writes contiguous block rows. For
field DCT in a frame picture, luma blocks zero and one write one line parity
and blocks two and three the other, with doubled row stride. Chroma stays
frame-organized.

## Motion and predicted pictures

A nonzero `motion_code` carries a sign bit and, when `f_code - 1` is nonzero, a
residual. With `r_size = f_code - 1` and `f = 1 << r_size`, the differential
magnitude is `((abs(motion_code) - 1) * f) + motion_residual + 1`. It is added
to the applicable PMV and wrapped once into `[-16*f, 16*f-1]`. Frame vectors
update both PMV slots. Field vectors update one slot, with floor division for
the vertical predictor.

Motion vectors use half-luma-sample units. Signed odd coordinates use floor
division to select the integer source sample. Two-tap averages round with `+1`,
four-tap diagonal averages with `+2`. Chroma vectors are luma components
divided by two, truncated toward zero. Bidirectional prediction interpolates
each source, combines them as `(forward + backward + 1) >> 1`, adds the
residual once, and saturates to eight bits.

P modes follow Table B.3. A P macroblock without a forward vector, including a
skip, uses zero-vector prediction and resets the PMVs. B modes follow Table
B.4. A skipped B macroblock is permitted only after a coded inter macroblock,
inherits its directions and PMVs, and does not update them. Intra macroblocks
reset the PMVs unless concealment vectors are present. Frame-picture dual-prime
is P-only, uses Tables 7-11 and 7-12, validates all four plans, and averages
before residual addition.

For an interlaced sequence the frame-picture coded height is
`32 * ceil(vertical_size / 32)`. Visible traversal keeps the signalled height.
`chroma_420_type` must equal `progressive_frame`. A non-progressive frame does
not set `repeat_first_field`. At Main Level a progressive frame inside an
interlaced sequence may repeat a field only at 25, 30000/1001, or 30 Hz, with
the B-picture and height limits of Table 8-7, checked in presentation order.

## Field pictures

Two coded field pictures are reconstructed into one frame, frozen once, and
published as one `VideoEvent::Frame`. The first field is private assembly state
and is not an anchor.

### Coded-frame rules

Field pictures occur as adjacent pairs of one top and one bottom field in
either order.

Legal pairs: I/I and I/P form an I frame, P/P a P frame, and B/B a B frame.
Every other ordered pair, and two fields of the same parity, is invalid. A
progressive sequence contains only frame pictures. A repeat sequence header
does not precede the second field. A GOP header, sequence end, new sequence, or
format change cannot split a pair. Clean EOF after a complete pair is an
implicit sequence end. EOF after one field is an incomplete-pair error.

Both fields of an ordinary picture carry the same `temporal_reference` (6.3.9).
A low-delay big picture may make the two values differ, so pair recognition
uses adjacency, parity, and coding-type legality. The decoder does not
implement the clause C.7 VBV value `K` and accepts unequal low-delay pairs.

Fixed syntax for every accepted 4:2:0 field picture:
`progressive_sequence == 0`, `picture_structure` is Top or Bottom,
`top_field_first == 0`, `frame_pred_frame_dct == 0`, `repeat_first_field == 0`,
`progressive_frame == 0`, and `chroma_420_type == 0`. Per 6.3.10 the four
`f_code` values, intra DC precision, concealment flag, quantizer-scale type,
intra VLC format, alternate scan, VBV delay, and temporal reference may differ
between fields.

`VideoEvent::Frame` carries a `DecodedFrame` with a `CodedFrameKind`, a
`CodedFrameSyntax` (`Frame` or `Fields { first, second }` of
`CodedPictureInfo`), a `SharedFrame`, and a `PresentationCadence`.
`FieldParity` is `Top | Bottom`. The pair kind is derived after both coding
types are validated.

### Frame assembler

`FrameAssembler` sits between coded-picture reconstruction and complete-frame
reordering. It owns one full-frame `WritableFrame` lease, the first field's
metadata and coverage, and the expected second parity and legal coding types.
Each field writes only its parity rows. Completion consumes the assembler and
freezes the lease once, with no pixel copy. The codec bound stays at two
complete I/P anchors plus one writable candidate.

| State | Input | Action | Next |
| --- | --- | --- | --- |
| Idle | Frame-picture header | Ordinary one-picture path | Active frame picture |
| Idle | First field header | Allocate one lease, create `FrameAssembler` | Active first field |
| Active first field | Complete coverage | Keep lease and metadata, no freeze, no publish | Awaiting second field |
| Awaiting second field | Opposite parity, legal type | Start second field in the kept lease | Active second field |
| Awaiting second field | Same parity, illegal type, frame picture, GOP, sequence or format boundary, EOF | Report malformed pair at that position, discard lease | Failed |
| Active second field | Complete coverage | Freeze once, apply output and anchor rules | Idle |
| Active first or second field | Any failure | Discard both fields and the lease, anchors unchanged | Failed |

Until both fields succeed there is no shared handle, no frame event, no anchor
change, and no cadence change. An accepted boundary cannot flush the first
field. The second P field may predict from the completed first field of its own
frame. Each prediction is formed in fixed-size scratch from an immutable borrow
of the reference samples, and that borrow ends before the candidate is written.
No whole field is copied.

### Reference selection

| Current picture | Permitted temporal sources |
| --- | --- |
| I field | None. Concealment vectors form no prediction |
| First P field | Fields of the most recent complete I/P frame |
| Second P field of P/P | Current first field plus the applicable field of the previous complete I/P frame |
| Second P field of I/P | Current first I field only (7.6.3.5) |
| Either B field | Fields of the two most recent complete I/P frames |

For a second P field the current first field is the opposite-parity reference
and the older anchor is the same-parity reference. Field-based and 16x8 vectors
select a field with `motion_vertical_field_select`. A missing older reference
is diagnosed as `ReferenceUnavailable` only when a prediction uses it, so a
leading P header is legal. An I/P pair needs no older anchor, and a P/P pair
needs none when its first field is intra and every second-field prediction
selects the current first field. For an I/P pair, 7.6.3.5 forbids a non-intra
macroblock without a forward vector, dual-prime, same-parity field selection,
and a skipped macroblock. B fields select only complete past or future frames.
A complete B/B frame is emitted and does not become an anchor.

### Geometry and motion modes

For an interlaced sequence, clause 6.3.3 defines
`mb_width = ceil(horizontal_size / 16)`,
`field_picture_mb_height = ceil(vertical_size / 32)`, and
`frame_picture_mb_height = 2 * ceil(vertical_size / 32)`. Field-picture
macroblock rows map to alternating rows of the full-frame allocation. Each
field is coverage-checked over `mb_width * field_picture_mb_height`.

Table 6-18 `field_motion_type`: `00` reserved, rejected. `01` field-based, one
vector per active direction. `10` 16x8, upper and lower vectors per active
direction, field pictures only. `11` dual-prime, accepted for P forward
prediction only.

Dual-prime is valid only in P pictures with forward prediction and only when no
B picture lies between the predicted and reference fields or frames. For field
pictures the Table 7-12 multiplier is one. Each derived component is the
encoded component divided by two with nearest-half rounding away from zero,
plus its `dmvector` (Table B.11: 0, +1, or -1). The vertical component also
adds `e = -1` for a top destination and `e = +1` for a bottom destination. The
same-parity prediction uses the older anchor. The opposite-parity prediction
uses the current first field for a second P field, otherwise the older anchor.
The two predictions are averaged, and both forward PMV slots inherit the
encoded vector. The decoder accepts M1 to M4 for field pictures. An intervening
B picture after a dual-prime P anchor is rejected at its coding type. I/P and
B-field dual-prime values are malformed at `field_motion_type`, and a missing
older same-parity anchor is reported there too.

When `concealment_motion_vectors` is set, every intra macroblock carries one
implicit field-based forward vector and a marker bit, with no
`field_motion_type`. The decoder loads the vector into both forward PMV slots,
validates the marker, and forms no prediction. Clause 7.6.3.9 leaves recovery
to the decoder, and the decoder performs none.

### Presentation cadence

A field pair has exactly two field periods. Its first output parity comes from
the first coded field's `picture_structure`. Per 7.1 and 6.1.1.11 complete
frames are reordered, then 7.12 requires global top/bottom alternation, so
cadence validation runs in presentation order with one parity tracker for frame
pictures and field pairs.

Every cadence or reference condition decidable in presentation order runs
before `freeze`. Only then may the decoder emit a B frame, install or rotate an
anchor, flush a delayed anchor, or advance cadence. A non-low-delay I/P anchor
is frozen before later B frames use it, so its cadence is checked when the
preceding reordered frames become known. The next writable candidate is not
frozen when that deferred check fails.

## Output and ownership

`FormatChanged` publishes checked layout, aspect ratio, chroma format, exact
extended frame rate, and display metadata. `Frame` owns an immutable frame
handle, coded syntax, reconstruction diagnostics, and exact presentation
duration. `StreamEnded` identifies a sequence end code or accepted clean EOF
and its position.

The decoder keeps `past` and `future` complete I/P anchors. A B picture emits
immediately and is not retained. Completion of the next I/P emits the old
future, rotates it to past, and installs the new future. Coded `I0 P3 B1 B2`
emits `I0 B1 B2 P3`. Closed or broken leading GOP intervals mask an older
forward source. `FrameStore` separates a unique writable lease from a cloneable
immutable handle, and `freeze` consumes the writable owner without a pixel
copy. Two anchors plus one candidate are the decoder-owned maximum. Queued or
consumer-retained outputs need additional platform or PSRAM slots.

## Validation and diagnostics

Points that cause wrong output when implemented incorrectly:

- DC predictors reset at each slice start.
- The first macroblock address in a slice row comes from the slice increment.
- Escape codes use MPEG-2 semantics, not MPEG-1.
- Inverse quantization truncates signed values toward zero.
- Coefficient 63 gets the mismatch adjustment.
- Storage is rounded to macroblocks. Hashes exclude the padding.

Bit positions, zero-based from the first bit of the `picture_header()` or
`picture_coding_extension()` start code: `temporal_reference` 32–41,
`picture_coding_type` 42–44, `picture_structure` 54–55, `top_field_first` 56,
`frame_pred_frame_dct` 57, `repeat_first_field` 62, `chroma_420_type` 63,
`progressive_frame` 64. `field_motion_type` and `motion_vertical_field_select`
positions are recorded at parse time.

The decoder stops at the first corrupt or unsupported symbol and performs no
damaged-stream concealment. Each diagnostic names the controlling bit or symbol
position.

IDCT tests derive a floating-point reference from the Annex A formula,
independent of the production basis. They cover the Annex A set of 4096 DC and
coefficient-63 blocks, sparse and dense inputs, signed rounding, and both
saturation limits, and do not cover the complete IEEE Std 1180-1990 procedure.
Field-picture fixtures are literal and independent of production tables and
classifiers. They cover every legal and illegal pair type, both parity orders,
cadence, unavailable references, all motion modes, concealment vectors,
truncation, coverage, allocation and freeze counts, and the anchor bound. Chunk
and fuzz checks require identical results across input partitions.

## Non-normative project references

`docs/ARCHITECTURE.md` (subset and crate boundaries), `docs/TESTING.md`
(fixtures, oracles, black-box generators), `docs/PROVENANCE.md` (permitted
inputs), `platform/esp32p4/README.md` (ESP32-P4 kernels and PSRAM slots).
