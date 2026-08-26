# MPEG-2 scalar inverse DCT

## Normative basis

The implementation is derived from **ITU-T Recommendation H.262 (02/2000),
second edition**, clause 7.5 and normative Annex A. Clause 7.5 applies an
Annex A-conforming inverse DCT to each reconstructed coefficient block. Annex A
defines the normalized mathematical transform, nearest-integer rounding with
half values away from zero, the saturated output interval, and decoder accuracy
requirements. It incorporates IEEE Std 1180-1990 as an accuracy requirement.

The ITU publication remains external and is not stored in this repository:
<https://www.itu.int/rec/T-REC-H.262-200002-S/en>.

## Fixed-point derivation

For `N = 8`, define the one-dimensional normalized basis as
`B[x][u] = C(u) * cos((2*x + 1)*u*pi/16)`, where `C(0) = 1/sqrt(2)` and all
other `C(u)` values are one. The two-dimensional result before rounding is
`1/4` times the sum of `F[v][u] * B[x][u] * B[y][v]` over all `u` and `v`.

Production basis entries are independently rounded to signed Q22 integers. A
horizontal pass retains one Q22 factor and a vertical pass retains both factors;
there is no intermediate rounding. The final signed Q44 accumulator is divided
by `4 * 2^44`, rounding half values away from zero, and is then saturated to
`[-256, 255]`.

Every inverse-quantized coefficient is in `[-2048, 2047]`. Each Q22 basis row
has an absolute sum of 22,161,411, so the conservative final accumulator bound
is `2048 * 22,161,411^2 = 1,005,830,425,622,366,208`. This plus the rounding
offset remains below the signed 64-bit maximum. The reference path therefore
uses `i64` throughout without overflow, allocation, floating-point arithmetic,
or platform-dependent behavior.

## Verification boundary

Independent tests derive a floating-point reference directly from the Annex A
formula without reusing the production basis or separable fixed-point path.
They cover the Annex A set of 4096 DC/coefficient-63 blocks, sparse basis inputs,
dense inputs, signed rounding, and both saturation limits. Formal certification
against the complete IEEE Std 1180-1990 procedure is outside this repository's
current test-vector set and is not claimed by this note.
