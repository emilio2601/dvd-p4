# MPEG-2 interlaced frame pictures

## Scope and normative basis

The accepted interlaced milestone is Main Profile/Main Level 4:2:0 frame
pictures in an interlaced sequence. It includes I, P, and B pictures, frame-
and field-based prediction, frame and field DCT, skipped macroblocks, and
frame-level presentation reordering, including P-frame dual-prime prediction.
Field-picture assembly and its field-based, 16x8, and dual-prime modes are specified separately
in `docs/MPEG2_FIELD_PICTURES.md`.

The implementation is derived from **ITU-T Recommendation H.262 (02/2000),
second edition**, clauses 4.1, 6.1.1.1-6.1.1.4, 6.1.3, 6.2.3.1,
6.2.5-6.2.5.2.1, 6.3.3, 6.3.10, 6.3.17, 7.2.1, and 7.6-7.6.8;
Figures 6-10, 6-13, and 6-14; Tables 6-13, 6-17, 6-19, and 7-7 through
7-10; clause 7.12; clause 8.2.1 and Tables 8-5 and 8-7; and Annex B Tables
B.3, B.4, B.9, B.10, and B.14. The publication remains external:
<https://www.itu.int/rec/T-REC-H.262-200002-S/en>.

## Geometry and output

For `progressive_sequence == 0`, frame-picture macroblock height is
`2 * ceil(vertical_size / 32)`. Full-frame storage therefore rounds coded
height to a multiple of 32. Visible traversal remains the signalled width and
height; coded padding is neither hashed nor written to raw visible output.

Only `picture_structure == Frame` is accepted. `chroma_420_type` must equal
`progressive_frame`; a non-progressive frame cannot set `repeat_first_field`.
Presentation remains one immutable full-frame event, with metadata naming the
first output field and two- or three-field duration. Deinterlacing is consumer
policy.

For the accepted Main Profile/Main Level rates, a progressive frame in an
interlaced sequence may set `repeat_first_field` only at 25, 30000/1001, or
30 Hz. A B-picture cannot set it at 25 Hz or when the vertical size exceeds
480 lines; a Main Level sequence taller than 480 lines must be 25 Hz. Every
three-field picture outputs `first, other, first`.

Output cadence is validated after frame reordering. Fields must alternate
across picture boundaries: a two-field picture requires the next picture to
start with the same parity, while a three-field picture requires the next to
start with the opposite parity. A conflict is reported at the later
picture's `top_field_first` bit before that picture is published.

## Conditional macroblock syntax

For a macroblock with forward or backward motion, `frame_motion_type` is read
when `frame_pred_frame_dct == 0`. Value `01` selects field prediction, `10`
selects frame prediction, `00` is reserved, and `11` selects dual-prime in a P
picture. The same value is forbidden in B pictures. When
`frame_pred_frame_dct == 1`, frame prediction is implied.

`dct_type` is read after the conditional motion type and before the quantizer
when all of these hold:

- the picture is a frame picture;
- `frame_pred_frame_dct == 0`; and
- the macroblock is intra or carries a coded pattern.

It is absent for skipped and motion-only macroblocks. An absent value implies
frame DCT.

## Field-format vectors and prediction

Each active temporal direction in field mode carries two vector sets, in top-
then-bottom destination order. Every set reads `field_select` before the
horizontal and vertical vector components. `field_select == 0` selects the top
reference field and one selects the bottom.

For the vertical component of a field-format vector in a frame picture, the
predictor is `PMV DIV 2`, where `DIV` is floor division. The reconstructed
field-unit vector is stored into PMV multiplied by two. Horizontal components
use ordinary frame units. A frame-format vector updates both PMV slots; the two
field-format vectors update their slots independently.

A field plane view uses `base + parity * stride` and row stride `2 * stride`.
Luma prediction is 16x8 per destination field. Each 4:2:0 chroma prediction is
8x4 after signed luma-vector division by two, truncated toward zero. Integer
source coordinates use floor division by two, so negative odd vectors select
the preceding sample and interpolate forward. No edge clamping is performed.

Forward and backward predictions are interpolated independently. Their final
samples are combined as `(forward + backward + 1) >> 1`; residual is then
added once and saturated to `[0, 255]`.

## Frame-picture dual-prime

A dual-prime P macroblock carries one field-format forward vector with
interleaved horizontal and vertical `dmvector` values and no field-selection
bit. The encoded vector predicts each destination field from the same-parity
field of the most recent reference frame. A second vector predicts from the
opposite parity and is derived with the `top_field_first`-selected multipliers
from Tables 7-11 and 7-12, nearest-half rounding away from zero, the parity
vertical adjustment, and the transmitted `dmvector`.

The reconstructed field-unit vertical component is stored in both forward PMV
slots multiplied by two. All four source plans are validated before either
destination field is written; same- and opposite-parity predictions are then
averaged before residual addition. Use is P-only and records a reference-frame
constraint that rejects an intervening B picture before allocation.

## Field DCT

For macroblock row origin `Y`, luma blocks zero and one begin at `Y` and use
stride `2 * y_stride`; blocks two and three begin at `Y + y_stride` and use
the same doubled stride. Thus blocks zero/one reconstruct top-field lines and
two/three bottom-field lines. The two 4:2:0 chroma blocks remain frame
organised for both DCT types.

## Predictor and failure rules

Slice entry resets DC and both PMV banks. Ordinary intra macroblocks reset
PMVs; concealment vectors update forward PMVs without forming a prediction.
Non-intra macroblocks and skips reset DC predictors. A P macroblock without an
explicit forward vector, including a skipped P macroblock, uses frame-based
zero prediction and resets PMVs. A skipped B macroblock is frame-based,
inherits the previous explicit direction, uses the applicable primary PMVs,
and does not update PMVs.

Macroblock parsing uses draft quantizer, DC, PMV, and direction state. All
motion sets, residual blocks, and active source plans are complete and in
bounds before the destination or state is committed. A failed picture remains
private, is never frozen, and cannot rotate anchors or flush delayed output.

Anchor ownership remains frame based. Interlaced frame pictures use the same
two complete I/P anchors and one writable candidate as progressive pictures.
No program-stream demux, timestamps, audio, or display filtering enters the
`no_std` codec boundary.
