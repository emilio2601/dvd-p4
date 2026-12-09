# MPEG-2 decoder

The `mpeg2` crate decodes MPEG-2 Main Profile at Main Level 4:2:0 video.
The supported syntax is in [architecture](ARCHITECTURE.md).

## Normative basis

Source: [ITU-T H.262 (02/2000), second edition](https://www.itu.int/rec/T-REC-H.262-200002-S/en),
*Generic coding of moving pictures and associated audio information: Video*,
identical to ISO/IEC 13818-2:2000. Annexes A/B are normative, E informative.
Clause 8 takes precedence; 3.24 defines a coded picture.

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

Presentation aspect follows §6.3.3, Table 6-3, and §6.3.6. For a declared
display rectangle, the full-frame aspect is the header display aspect times
`coded_width / display_width` times `display_height / coded_height`.
The shared platform calculation uses reduced exact fractions. Square samples
use the coded dimensions. Without a display rectangle, the header aspect
applies. For example, a 720×480 coded frame with 4:3 display aspect and a
540×480 display rectangle has full-frame aspect 16:9. Independent numeric
tests cover these cases and invalid dimensions.

MPEG matrix codes 1, 4, and 7 select BT.709, FCC, and SMPTE 240M.
Codes 5 and 6 use BT.601, as do absent or unspecified matrix tags.
The renderer converts limited-range samples with [ITU-T H.273 (07/2024)](https://www.itu.int/rec/T-REC-H.273-202407-I/en),
Table 4 and equations 45–47. DVD subpicture palettes retain their own conversion.

## Streaming and transaction boundary

The decoder accepts arbitrary chunks and reports the consumed prefix.
`step` returns one `VideoEvent`, `NeedInput`, or `NeedFrame`; frame shortage
holds input until allocation succeeds. `finish_step` drains one event per
call, then reports completion.

A slice ends at 23 zero bits. `next_start_code()` requires zero alignment
bits and permits extra zero bytes. Slices cover contiguous raster intervals
from the next uncovered macroblock; Table 8-5 requires complete coverage.
Decode validates drafts before commit. A picture ends at a non-slice start
code or clean EOF after complete syntax/coverage. Clean EOF ends the
sequence; early EOF fails.

`release_intra_picture` accepts a container-confirmed picture end. It checks
full slice coverage and releases only a frame I-picture with temporal reference
zero. References and byte offsets survive; EOF does not repeat the picture.
See [DVD still boundaries](DVD_NAVIGATION.md#menus-and-commands).

## Quantization and coefficients

Quantizer matrices hold 64 nonzero bytes in default zigzag order. H.262
6.3.11 specifies eight for the first intra weight. Some DVD menus transmit
a different nonzero value. Normalize it to eight because intra DC uses
`intra_dc_precision` (7.4.2.3). Sequence headers reset both matrices; picture updates
persist until replacement/reset. Separate 4:2:0 chroma downloads fail.

The picture extension selects linear or Table 7-6 nonlinear scale for each
nonzero five-bit `quantiser_scale_code`. `intra_dc_precision` controls intra
DC; slice entry resets three predictors to `2^(7 + intra_dc_precision)`.
Non-intra blocks use `dct_coeff_first`, then `dct_coeff_next`.
Inverse quantization truncates toward zero, saturates to `[-2048, 2047]`,
and applies coefficient-63 mismatch control. Non-intra AC is
`(2*q + sign(q)) * weight * scale / 32`; default weight 16 lets P4 use
`(2*q + sign(q)) * scale / 2` with identical truncation. Run-level supplies
nonzero `q`; escape zero fails (H.262 6.3.11, 7.4.2.3, Table 7-6).

## Inverse DCT

For `N=8`, basis `B[x][u] = C(u)*cos((2*x+1)*u*pi/16)`, where
`C(0)=1/sqrt(2)` and other `C(u)=1`. The result is one quarter of the sum
of `F[v][u]*B[x][u]*B[y][v]` over `u,v`.

Scalar basis entries use signed Q22: one factor horizontally, both
vertically, rounded after accumulation. Divide signed Q44 by `4*2^44`,
round halves away from zero, clamp to `[-256,255]`. Absolute row sum is at
most 22,161,411; `[-2048,2047]` coefficients bound the accumulator at
`1,005,830,425,622,366,208`, with `i64` rounding room.
`B[7-x][u]=(-1)^u*B[x][u]` gives mirrored `even±odd` outputs in the same
accumulator order. `InverseDctKernel` must match all 64 scalar samples.
AArch64 playback uses NEON Q15 IDCT, motion prediction, and residual
addition. Other host targets use scalar Q22. Platform crates own architecture
code; tests compare each kernel with its scalar contract.

Q15 shifts horizontally by 14 to signed Q1 `i16`, vertically by 18;
rounds halves away from zero; clamps to `[-256,255]`. Row sum 173,136 bounds
the horizontal pass at 354,582,528 before shift, 21,642 after. Vertical bound:
3,747,009,312; SIMD uses 64-bit lanes. Tests compare 1,024 dense blocks with
peak error at most one. See [P4 kernels](../platform/esp32p4/README.md).

## Intra placement

4:2:0 macroblocks hold four luma blocks in 2-by-2 order, then Cb/Cr.
At row `r`, column `c`, luma starts at `(16c,16r)`, `(16c+8,16r)`,
`(16c,16r+8)`, `(16c+8,16r+8)`; chroma at `(8c,8r)`. Intra starts with
zero prediction and saturates to `[0,255]`. Frame DCT uses contiguous rows;
field DCT writes luma 0–1/2–3 to opposite parities at double stride,
with frame-organized chroma.

## Motion and predicted pictures

Nonzero `motion_code` carries sign and a residual when `f_code > 1`.
With `r_size = f_code - 1`, `f = 1 << r_size`, differential magnitude is
`(abs(motion_code)-1)*f + motion_residual + 1`. Add to PMV; wrap once into
`[-16*f,16*f-1]`. Frame vectors update both PMV slots; field vectors update
one, with floor division for vertical prediction.

Vectors use half-luma units and floor division for odd signed coordinates.
Two-tap averages round with `+1`, diagonal four-tap with `+2`. Chroma
vectors divide luma by two toward zero. Bidirectional output combines
interpolated sources as `(forward + backward + 1) >> 1`, adds residual,
and saturates to eight bits.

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

Adjacent opposite-parity fields freeze once into `VideoEvent::Frame`:
I/I or I/P (I), P/P (P), B/B (B). A frame, GOP, sequence boundary, format
change, or EOF between fields fails; complete pairs permit clean EOF.
Low-delay big pictures may differ in `temporal_reference`; pairing uses
adjacency, parity, and type. The parser rejects Clause C.7 VBV value `K`.

Field syntax sets `progressive_sequence`, `top_field_first`,
`frame_pred_frame_dct`, `repeat_first_field`, `progressive_frame`, and
`chroma_420_type` to zero; `picture_structure` is Top or Bottom. Each field
can set its own `f_code`, intra DC precision, concealment, scale type, VLC
format, scan, VBV delay, and temporal reference (H.262 6.3.10).
`CodedFrameSyntax::Fields` keeps both picture records, parity, and pair kind.

`FrameAssembler` holds one writable frame and first-field metadata.
Fields write their parity rows; a valid second field completes coverage
and freezes once. Failure drops the frame and keeps anchors/cadence.
Second P fields predict from the first through fixed-size scratch.
The decoder holds two complete I/P anchors and one candidate at most.

| Field | Permitted prediction source |
| --- | --- |
| I | none; concealment vectors form no prediction |
| First P | most recent complete I/P frame |
| Second P of P/P | current first field and applicable older anchor field |
| Second P of I/P | current first I field only (7.6.3.5) |
| B | two most recent complete I/P frames |

Second P fields use first-field opposite parity or older-anchor same
parity. `motion_vertical_field_select` selects field/16x8 sources; missing
sources fail. I/P inter macroblocks require explicit forward vectors and
reject dual-prime, same-parity selection, and skips. B uses complete anchors.

Interlaced geometry (6.3.3): `mb_width = ceil(width/16)`,
`field_mb_height = ceil(height/32)`, `frame_mb_height = 2*ceil(height/32)`.
Each field covers `mb_width*field_mb_height` blocks in alternating rows.
Table 6-18 `field_motion_type`: `01` field, `10` 16x8, `11` dual-prime P
forward, `00` reserved. Dual-prime uses adjacent I/P anchors in coding order. Field Table 7-12 uses multiplier one: divide each component by
two, round nearest with halves away from zero, add `dmvector` (Table B.11:
0, +1, −1), then vertical `e = −1` for top or `+1` for bottom destination.
Same parity uses the older anchor; opposite parity uses the first field
for second P, otherwise the older anchor. Average predictions before
residual; both forward PMV slots inherit the encoded vector. M1–M4 are
accepted. I/P or B dual-prime and missing older same-parity source fail at
`field_motion_type`; B after a dual-prime P fails at its coding type.

Intra concealment motion carries an implicit field-based forward vector
and marker; it updates both forward PMV slots with zero prediction
(7.6.3.9). Pairs span two field periods and keep first coded parity across
edit/cell boundaries (7.12). Complete frames reorder under 7.1/6.1.1.11.
References are checked before `freeze` and anchor rotation.

## Output and ownership

`FormatChanged` gives layout, aspect, chroma, exact frame rate, display
metadata. `Frame` owns immutable pixels, syntax, diagnostics, duration.
`StreamEnded` gives sequence end or clean EOF position. A sequence header
after `sequence_end_code` starts a new `video_sequence()` (6.2.2); other
units after it are errors.

P uses the latest I/P anchor; B uses `past`/`future` and emits immediately.
A leading backward-only or intra B can use past alone. The next I/P emits
old `future`, rotates it to `past`, and installs its anchor:
`I0 P3 B1 B2` emits `I0 B1 B2 P3`. Closed/broken leading GOPs mask the older
source. Fresh open GOPs skip leading B after I until the next I/P while
checking headers/slice starts (H.262 6.2.2.4, 6.3.8).
`FrameStore` provides writable leases; `freeze` consumes a lease into an
immutable handle. Platform slots hold queued output.

## Validation and diagnostics

The slice increment gives its first macroblock address. Errors identify
the first corrupt or unsupported symbol. Header-start bit positions: `temporal_reference` 32–41,
`picture_coding_type` 42–44, `picture_structure` 54–55, `top_field_first` 56,
`frame_pred_frame_dct` 57, `repeat_first_field` 62, `chroma_420_type` 63,
`progressive_frame` 64. Parsing records motion-type/field-selector positions.

Independent Annex A IDCT checks 4,096 DC/coefficient-63 blocks,
sparse/dense inputs, rounding, saturation. IEEE 1180-1990 tests use the full
procedure. Literal field fixtures check pairs, parity, cadence, reference
loss, motion, concealment, truncation, coverage, allocation/freeze count,
and anchor bounds. Chunk/fuzz plans must agree.
