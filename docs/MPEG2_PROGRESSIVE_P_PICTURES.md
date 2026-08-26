# MPEG-2 progressive P frame pictures

## Normative basis and scope

The implementation is independently derived from **ITU-T Recommendation H.262
(02/2000), second edition**, clauses 4.1, 6.1.2, 6.2.2.1, 6.2.5 through 6.2.6,
6.3.3, 6.3.10 through 6.3.11, 6.3.17 through 6.3.18, 7.2 through 7.6.8, and
Annex B Tables B.1, B.3, B.9, B.10, and B.12 through B.14. Profile and level
bounds use clause 8 and Tables 8-5 and 8-8. The ITU publication remains external:
<https://www.itu.int/rec/T-REC-H.262-200002-S/en>.

The accepted pixel-producing scope is progressive Main Profile/Main Level 4:2:0
frame I and P pictures with `frame_pred_frame_dct` set. Field prediction, field
DCT, dual-prime, B pictures, scalable modes, and damaged-stream concealment are
not approximated.

## Syntax and state

All seven P-picture macroblock-type combinations in Table B.3 are decoded as
semantic quantizer, forward-vector, coded-pattern, and intra flags. Table B.9
selects the six 4:2:0 residual blocks. A non-intra coded block uses the special
`dct_coeff_first` run-zero/level-one code before default `dct_coeff_next`
syntax. Non-intra inverse quantization applies the signed odd reconstruction
term, the active common non-intra matrix, saturation, and mismatch control.

Slice entry resets the three DC predictors and all PMVs. A non-intra macroblock
resets DC predictors. A P macroblock without an explicit forward vector uses
zero-vector prediction and resets PMVs. Address gaps between explicitly coded
macroblocks reconstruct skipped macroblocks with zero-vector prediction and
reset both DC and PMV state; leading and trailing skips are not inferred.
Intra macroblocks reuse the scalar I-picture path and either reset PMVs or
consume syntax-only concealment vectors as specified in
`docs/MPEG2_MOTION_VECTORS.md`.

## Prediction and ownership

Motion vectors use half-luma-sample units. Signed odd components use floor
division to locate the integer source sample. Horizontal and vertical phases
round two-sample averages with `+1`; the combined phase rounds four samples with
`+2`. For 4:2:0, each luma component is first divided by two with truncation
toward zero to obtain the chroma vector. A checked wrapper validates all source
taps and destinations before the allocation-free scalar kernel writes pixels.
Architecture-specific optimized kernels must match this scalar reference.

The streaming decoder retains a clone of every complete I or P frame and emits
another clone of the same immutable allocation. A P picture requires that
reference before allocation and otherwise returns `ReferenceUnavailable`.
The retained reference changes only after complete picture coverage and a
successful no-copy freeze. Compatible repeated sequence headers preserve it;
a layout change clears it. Thus decoding owns at most one frozen reference and
one writable current frame, while output consumers control any additional pool
leases.

## Independent validation

Unit fixtures transcribe every Table B.3 and Table B.9 code literally, exercise
Table B.10 through the separate motion tests, and assemble non-intra first
coefficients without production encoders. Slice fixtures cover an interior
skipped macroblock, explicit and implicit zero vectors, patterned residuals,
reference absence, and arbitrary stream chunk boundaries. Scalar prediction
fixtures independently calculate all four half-sample phases, negative odd
flooring, and edge rejection.

Independently hand-packed streams record exact expected samples and frame hashes
for positive and negative half-pixel vectors, `f_code` residuals, PMV carry,
slice reset, 4:2:0 chroma phases, intra macroblocks in P pictures, and common
non-intra matrices loaded by both sequence headers and picture extensions. The
matrix fixtures cover persistence and residual reconstruction in every 4:2:0
plane. A separate black-box-generated I-P-P stream
exercises encoder-selected prediction and residual modes. All are decoded by
FFmpeg 8.1.1 strictly as a black-box oracle; commands, executable digest,
stream digests, output digests, and per-plane metrics are recorded under
`testdata/`. Independently packed negative controls also pin exact syntax error
positions and prove that failed P-picture candidates are never published.
Focused parser and decoder fuzz campaigns use the tracked streams as seeds. No
codec/player source or decoded derivative is tracked.
