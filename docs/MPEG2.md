# MPEG-2 decoder

The `mpeg2` crate decodes MPEG-2 Main Profile at Main Level 4:2:0 video.
The supported syntax is in [architecture](ARCHITECTURE.md).

## Normative basis

**ITU-T Recommendation H.262 (02/2000), second edition**, *Information
technology - Generic coding of moving pictures and associated audio
information: Video*, identical to ISO/IEC 13818-2:2000.

- Publisher record: <https://www.itu.int/rec/T-REC-H.262-200002-S/en>

Annexes A and B are normative; Annex E is informative. Clause 8 takes
precedence. Clause 3.24 defines a coded picture.

| Area | H.262 (02/2000) basis |
| --- | --- |
| Headers and extensions | 6.2.1–6.2.3.7.2; 6.3.1–6.3.20; Tables 6-1–6-14 |
| Slices and blocks | 5.2.2–5.2.3; 6.1.1.4; 6.2.4–6.2.6; 7.1–7.4.5; Tables 7-1–7-6; Annex B Tables B.1–B.16 |
| Inverse DCT | 7.5; Annex A; IEEE Std 1180-1990 |
| Prediction and fields | 6.1.1–6.1.3; 6.3.17–6.3.18; 7.6–7.6.8; Figures 6-10, 6-13–6-14, 7-11; Tables 6-17–6-19, 7-7–7-14; Annex C.7 |
| Output and cadence | 6.1.1.11; 7.1, 7.12; 8.2.1; Tables 8-5, 8-7 |
| Profile and limits | Clause 8, Tables 8-1–8-3, 8-5, 8-8; Annex E Tables E.8, E.9, E.15, E.16, E-23; [decoder subset](ARCHITECTURE.md) |

Visible 4:2:0 traversal uses 6.1.1.2, 6.1.1.8, and 6.1.3. SHA-256 follows
NIST FIPS 180-4.

## Streaming and transaction boundary

The decoder consumes arbitrary byte chunks and reports the exact consumed
prefix. Each `step` returns at most one `VideoEvent`, `NeedInput`, or
`NeedFrame`. On a frame shortage it consumes no input until allocation
succeeds. `finish_step` drains final events one at a time, then reports
completion.

A slice ends at the next 23 zero bits. `next_start_code()` requires zero
alignment bits and permits extra zero bytes. Each slice covers one contiguous
raster interval from the next uncovered macroblock. Table 8-5 requires
complete macroblocks. The decoder validates a draft before commit. A picture
ends at the next non-slice start code or clean EOF after complete syntax and
coverage; that EOF acts as sequence end. Earlier EOF is an error.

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
For the default non-intra matrix, every weight is 16. The P4 path uses
`(2*q + sign(q)) * scale / 2` with the same signed truncation. A nonzero
run-level symbol supplies `q`; escape level zero is invalid. This follows
H.262 (02/2000), clauses 6.3.11 and 7.4.2.3, and Table 7-6.

## Inverse DCT

For `N=8`, basis `B[x][u] = C(u)*cos((2*x+1)*u*pi/16)`, where
`C(0)=1/sqrt(2)` and other `C(u)=1`. The result is one quarter of the sum
of `F[v][u]*B[x][u]*B[y][v]` over `u,v`.

The scalar reference rounds basis entries to signed Q22. It uses one Q22
factor horizontally and both factors vertically, with no intermediate
rounding. Divide the signed Q44 accumulator by `4*2^44`, round halves away
from zero, then clamp to `[-256,255]`. A basis row sums to at most
22,161,411 in absolute value. Coefficients in `[-2048,2047]` bound the
accumulator by `1,005,830,425,622,366,208`, leaving rounding room in `i64`.
Symmetry `B[7-x][u]=(-1)^u*B[x][u]` forms mirrored `even±odd` outputs
without changing accumulator order. Platform `InverseDctKernel` policies
must match all 64 scalar samples; P4 PIE lives in its platform crate.

The opt-in Q15 kernel shifts the horizontal pass by 14 to signed Q1 `i16`
and the vertical pass by 18, rounds halves away from zero, then clamps to
`[-256,255]`. Row sum 173,136 bounds the horizontal pass at 354,582,528
before shifting and 21,642 after it. The vertical bound is 3,747,009,312;
SIMD uses 64-bit lanes. Tests compare 1,024 dense blocks with peak error at
most one. See the [P4 kernel](../platform/esp32p4/README.md).

## Intra placement

A 4:2:0 macroblock has four luma blocks in 2-by-2 order, then Cb and Cr.
At row `r`, column `c`, luma starts at `(16c,16r)`, `(16c+8,16r)`,
`(16c,16r+8)`, `(16c+8,16r+8)`; chroma at `(8c,8r)`. Intra output
saturates to `[0,255]` from zero prediction. Frame DCT writes contiguous
rows. Field DCT sends luma blocks 0–1 to one line parity and 2–3 to the
other at double stride; chroma remains frame-organized.

## Motion and predicted pictures

A nonzero `motion_code` carries sign and, when `f_code > 1`, a residual.
For `r_size = f_code - 1` and `f = 1 << r_size`, differential magnitude is
`(abs(motion_code)-1)*f + motion_residual + 1`; add it to PMV and wrap once
into `[-16*f,16*f-1]`. Frame vectors update both PMV slots; field vectors
update one, with floor division for vertical prediction.

Vectors use half-luma units. Odd signed coordinates use floor division.
Two-tap averages round with `+1`, diagonal four-tap with `+2`. Chroma
components divide luma vectors by two toward zero. Bidirectional prediction
combines interpolated sources as `(forward + backward + 1) >> 1`, adds the
residual, and saturates to eight bits.

P modes follow Table B.3; an absent forward vector uses zero prediction and
resets PMVs. B modes follow Table B.4; a skip follows coded inter, inherits
directions and PMVs, and leaves PMVs fixed. Intra resets PMVs except with
concealment vectors. P-only frame dual-prime uses Tables 7-11 and 7-12,
validates four plans, and averages before adding residual.

For interlaced sequences, coded frame height is
`32*ceil(vertical_size/32)`; visible height remains signalled.
`chroma_420_type` equals `progressive_frame`. Non-progressive frames clear
`repeat_first_field`. At Main Level, progressive frames in interlaced
sequences repeat a field only at 25, 30000/1001, or 30 Hz and within
Table 8-7 B-picture/height limits, checked in presentation order.

## Field pictures

Adjacent opposite-parity fields form one `VideoEvent::Frame` after one
freeze. Pairs are I/I and I/P (I frame), P/P (P frame), or B/B (B frame).
A frame picture, GOP, sequence boundary, format change, or EOF between
fields fails; a complete pair may end at clean EOF. Low-delay big pictures
may have different `temporal_reference` values, so adjacency, parity, and
type determine pairing. Clause C.7 VBV value `K` is outside the subset.

Field syntax sets `progressive_sequence`, `top_field_first`,
`frame_pred_frame_dct`, `repeat_first_field`, `progressive_frame`, and
`chroma_420_type` to zero; `picture_structure` is Top or Bottom. Each field
can set its own `f_code`, intra DC precision, concealment, scale type, VLC
format, scan, VBV delay, and temporal reference (H.262 6.3.10).
`CodedFrameSyntax::Fields` keeps both picture records, parity, and pair kind.

`FrameAssembler` holds one writable frame and first-field metadata. Each
field writes its parity rows. A valid second field completes coverage and
freezes once. A failed pair drops the frame and keeps anchors and cadence.
The second P field can predict from the first through fixed-size scratch.
The decoder owns at most two complete I/P anchors and one candidate.

| Field | Permitted prediction source |
| --- | --- |
| I | none; concealment vectors form no prediction |
| First P | most recent complete I/P frame |
| Second P of P/P | current first field and applicable older anchor field |
| Second P of I/P | current first I field only (7.6.3.5) |
| B | two most recent complete I/P frames |

For a second P field, the first field supplies opposite parity and the older
anchor supplies same parity. `motion_vertical_field_select` chooses the
source for field and 16x8 vectors. A selected missing source fails. I/P
requires explicit forward vectors for inter macroblocks and forbids
dual-prime, same-parity selection, and skips. B uses complete anchors.

For interlaced video, 6.3.3 gives `mb_width = ceil(width/16)`,
`field_mb_height = ceil(height/32)`, and `frame_mb_height =
2*ceil(height/32)`. Each field covers `mb_width*field_mb_height` blocks in
alternating rows. Table 6-18 `field_motion_type` values are `01` field,
`10` 16x8, `11` dual-prime P forward, and `00` reserved. Dual-prime requires
no intervening B picture. In field pictures, Table 7-12 uses multiplier one:
round each encoded component divided by two to nearest half away from zero,
add `dmvector` (Table B.11: 0, +1, −1), then add vertical `e = −1` for top
or `+1` for bottom destination. Same-parity prediction uses the older
anchor. Opposite parity uses current first field for a second P, otherwise
the older anchor. Average both predictions before residual addition; both
forward PMV slots inherit the encoded vector. The decoder accepts M1–M4.
Invalid I/P or B dual-prime and missing older same-parity source fail at
`field_motion_type`. A B after a dual-prime P anchor fails at its coding type.

Concealment motion on an intra macroblock carries an implicit field-based
forward vector and marker. It updates both forward PMV slots and leaves
prediction empty (7.6.3.9). A pair spans two field periods and retains
its first coded parity across edit or cell boundaries (7.12). Complete
frames reorder under 7.1 and 6.1.1.11. Reference checks precede `freeze`
and anchor rotation.

## Output and ownership

`FormatChanged` publishes layout, aspect, chroma, exact frame rate, and
display metadata. `Frame` owns immutable pixels, coded syntax, diagnostics,
and duration. `StreamEnded` identifies sequence end or clean EOF position.

The decoder keeps `past` and `future` I/P anchors. B emits immediately.
The next I/P emits old `future`, rotates it to `past`, and installs the new
anchor: `I0 P3 B1 B2` emits `I0 B1 B2 P3`. Closed or broken leading GOP
intervals mask the older source. A fresh open GOP skips leading B after I
until the next I/P, while checking headers and slice starts. This follows
H.262 (02/2000) 6.2.2.4 and 6.3.8.
`FrameStore` separates a writable lease from an immutable handle. `freeze`
consumes the lease. Two anchors and one candidate are the decoder maximum;
queued output needs platform slots.

## Validation and diagnostics

Critical checks include slice-start DC reset, first macroblock address from
the slice increment, MPEG-2 escape semantics, signed truncation in inverse
quantization, coefficient-63 mismatch adjustment, and visible-only hashes.
The parser reports the first corrupt or unsupported symbol; it performs no
damaged-stream concealment. Bit positions from the first bit of the header
start code are `temporal_reference` 32–41, `picture_coding_type` 42–44,
`picture_structure` 54–55, `top_field_first` 56,
`frame_pred_frame_dct` 57, `repeat_first_field` 62,
`chroma_420_type` 63, and `progressive_frame` 64. Motion-type and field
selector positions are recorded during parsing.

An independent Annex A IDCT reference covers 4,096 DC/coefficient-63
blocks, sparse/dense inputs, rounding, and saturation. IEEE 1180-1990
conformance uses its full procedure. Literal field fixtures cover pairs,
parity, cadence, reference loss, motion, concealment, truncation, coverage,
allocation/freeze count, and anchor bounds. Chunk and fuzz plans must agree.
