# MPEG-2 decoder design

This note records the current implementation invariants behind the accepted
contract in `docs/MPEG2_SUBSET.md`. It is not an additional scope declaration.
All syntax and reconstruction rules are independently derived from **ITU-T
Recommendation H.262 (02/2000), second edition**. The authoritative clause map
and publication identity are in `docs/MPEG2_REFERENCES.md`; the publication
remains external to this repository.

## Streaming and transaction boundary

Start-code assembly and picture reconstruction are incremental. The decoder
consumes arbitrary byte chunks, reports the exact consumed prefix, and returns
at most one `VideoEvent`, `NeedInput`, or `NeedFrame` from each `step`. A
temporary frame shortage retains the validated pending picture and consumes no
additional input until allocation succeeds. `finish_step` drains final events
one at a time before reporting completion.

This behavior follows H.262 clauses 5.2.2–5.2.3, 6.1.2–6.1.2.2, 6.2.1,
6.2.3.7, 6.2.4–6.2.6, 6.3.2, and 6.3.16–6.3.18, plus Table 8-5. A slice ends
when the next 23 bits are zero; the following `next_start_code()` syntax
requires zero alignment bits and permits additional zero bytes. Each accepted
slice starts at the next uncovered macroblock and extends one contiguous,
raster-ordered coverage interval. Overlap, a gap, or an incomplete final
coverage interval prevents publication.

Each macroblock is parsed into draft quantizer, DC-predictor, motion-predictor,
and direction state. Bounds, syntax, residuals, and all active source plans are
validated before state or destination samples are committed. Earlier complete
macroblocks may have modified the private writable candidate, but a failed
candidate is never frozen, emitted, or installed as a reference.

A picture completes only when a following non-slice start code is known or
clean EOF follows complete final-slice syntax and coverage. H.262 clause 6.2.2
defines `sequence_end_code`; accepting clean EOF at this exact boundary is the
project's interoperability policy, not damaged-stream recovery.

## Quantization, coefficients, and IDCT

Sequence and picture quantizer-matrix downloads follow clauses 6.2.2.1,
6.2.3.2, 6.3.3, 6.3.11, 7.3.1, and 7.4.1–7.4.5, Figure 7-2, and Tables
7-4–7-6. A transmitted matrix contains exactly 64 nonzero bytes in the default
zigzag order; the first intra value must be eight. It is validated at the
transmitted position and stored in coefficient-raster order. A sequence header
resets defaults. A picture-level common 4:2:0 update applies to the active
picture and persists until replaced or reset. Separate chroma downloads are
malformed for accepted 4:2:0 streams.

The picture-coding extension selects the linear or Table 7-6 nonlinear mapping
from each nonzero five-bit `quantiser_scale_code`. The selected mapping and
active intra/non-intra matrices are snapshotted in the active picture. Intra
DC reconstruction remains controlled by `intra_dc_precision` rather than the
quantizer-scale mapping.

Intra DC and AC syntax follows clauses 6.2.6, 6.3.10, 6.3.18, 7.2.1–7.3,
Figures 7-2–7-3, and Annex B Tables B.12–B.16. Slice entry resets the three DC
predictors to `2^(7 + intra_dc_precision)`. Each block uses the selected
default/alternate VLC and normal/alternate inverse scan. Non-intra blocks use
the `dct_coeff_first` rule followed by `dct_coeff_next` syntax. The portable,
checked coefficient and inverse-quantization paths remain the correctness
references for optimized tables and platform kernels.

Inverse quantization performs signed truncation toward zero, saturation to
`[-2048, 2047]`, and coefficient-63 mismatch control exactly as specified by
clauses 7.4.1–7.4.5. Non-intra AC reconstruction uses
`(2*q + sign(q)) * weight * scale / 32`. IDCT numerical contracts, rounding,
range proofs, and independent validation are recorded separately in
`docs/MPEG2_IDCT.md`.

## Intra placement

H.262 clause 6.1.3 and Figure 6-10 define a 4:2:0 macroblock as four luma
blocks in 2-by-2 raster order followed by Cb and Cr. At macroblock row `r` and
column `c`, luma blocks begin at `(16c,16r)`, `(16c+8,16r)`,
`(16c,16r+8)`, and `(16c+8,16r+8)`; chroma blocks begin at `(8c,8r)` in
their half-resolution planes. Intra output adds the spatial result to a zero
prediction and saturates to `[0,255]`; there is no extra 128-level shift.

Frame DCT writes the ordinary contiguous block rows. For field DCT in a frame
picture, luma blocks zero and one write one line parity and blocks two and three
the other, each with doubled row stride. Chroma stays frame-organized. Field-
picture placement, pairing, and first-field self-reference are specified in
`docs/MPEG2_FIELD_PICTURES.md`.

## Motion and predicted pictures

Motion syntax and prediction follow clauses 4.1, 6.2.5–6.2.5.2.1, 6.3.10,
7.6.3–7.6.8, Tables 7-7–7-14, and Annex B Tables B.9–B.11. A nonzero
`motion_code` carries a sign bit and, when `f_code - 1` is nonzero, a residual.
For `r_size = f_code - 1` and `f = 1 << r_size`, its differential magnitude is
`((abs(motion_code) - 1) * f) + motion_residual + 1`. The signed differential
is added to the applicable PMV and wrapped once into `[-16*f, 16*f-1]`. Frame
vectors update both PMV slots; field vectors update their slots independently
and use floor division for the vertical predictor. Forward and backward PMV
banks remain independent.

Motion vectors use half-luma-sample units. Signed odd coordinates use floor
division to select the integer source sample. Horizontal and vertical two-tap
averages round with `+1`; diagonal four-tap averages round with `+2`. For
4:2:0, luma vector components are divided by two with truncation toward zero
to obtain chroma vectors. Bidirectional prediction interpolates each source
independently, combines them as `(forward + backward + 1) >> 1`, adds the
residual once, and saturates to eight bits. Checked geometry validates every
source tap and destination before the allocation-free scalar kernel writes.

P-picture modes follow Annex B Table B.3. A P macroblock without an explicit
forward vector, including a skip, uses zero-vector prediction and resets PMVs.
B-picture modes follow Table B.4. A skipped B macroblock is permitted only
after an explicit inter macroblock, inherits its directions and current PMVs,
and does not update them. Intra macroblocks reset PMVs unless syntax-only
concealment vectors are present; those vectors maintain predictor continuity
but do not invoke damaged-stream recovery.

Interlaced frame pictures use the conditional motion type and `dct_type` rules
in clauses 6.2.5, 6.3.10, 6.3.17, and 7.6. Field prediction reconstructs each
destination parity from its selected reference field. Frame-picture dual-prime
is P-only: it forms same- and opposite-parity predictions using Tables 7-11
and 7-12, validates all four plans, and averages before residual addition.
Field-picture 16x8 and dual-prime behavior is in
`docs/MPEG2_FIELD_PICTURES.md`.

For an interlaced sequence, frame-picture coded height is
`32 * ceil(vertical_size / 32)` even though visible traversal retains the
signalled height. `chroma_420_type` must equal `progressive_frame`, and a
non-progressive frame cannot request `repeat_first_field`. For Main Level, a
progressive frame inside an interlaced sequence may repeat a field only at 25,
30000/1001, or 30 Hz, with the additional B-picture and height restrictions in
Table 8-7. These checks apply in presentation order rather than coded order.

## References, ownership, and output

The output and reordering model follows clauses 6.1.1.11, 6.2.2, 6.3.3,
6.3.6, 6.3.10, 7.1, 7.12, and 8.2.1, Figure 7-11, and Tables 8-5 and 8-7.
`FormatChanged` publishes checked layout, aspect ratio, chroma format, exact
extended frame rate, and retained display metadata. `Frame` owns an immutable
frame handle, coded syntax, reconstruction diagnostics, and exact presentation
duration. `StreamEnded` identifies an explicit sequence end or accepted clean
EOF and its exact position.

The decoder keeps `past` and `future` complete I/P anchors. The future anchor
is delayed output; a B picture uses the available past/future sources, emits
immediately, and is never retained. Completing the next I/P emits the old
future, rotates it to past, and installs the new future. Thus coded
`I0 P3 B1 B2` emits `I0 B1 B2 P3` without a temporal-reference sorting queue.
Closed/broken leading GOP intervals mask an older forward source; an unavailable
source is diagnosed only when a macroblock actually selects it.

`FrameStore` separates a unique writable lease from a cloneable immutable
handle. Freezing consumes the writable owner without copying pixels. Two
anchors plus one candidate are the decoder-owned maximum; queued or consumer-
retained distinct outputs require additional platform slots. Repeated cadence
does not duplicate reconstruction or storage. Interlaced field order and
repeat-first-field constraints are checked after presentation reordering;
deinterlacing and clock policy remain outside the codec.
