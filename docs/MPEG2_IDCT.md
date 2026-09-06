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

The scalar implementation uses the exact basis symmetry
`B[7-x][u] = (-1)^u * B[x][u]`. Each one-dimensional pass accumulates four
even-frequency and four odd-frequency partial results, then forms each mirrored
output pair as `even + odd` and `even - odd`. This halves the multiply count
without changing accumulator order within either parity group, introducing an
intermediate rounding step, or changing the fixed-point definition above.

Every inverse-quantized coefficient is in `[-2048, 2047]`. Each Q22 basis row
has an absolute sum of 22,161,411, so the conservative final accumulator bound
is `2048 * 22,161,411^2 = 1,005,830,425,622,366,208`. This plus the rounding
offset remains below the signed 64-bit maximum. The reference path therefore
uses `i64` throughout without overflow, allocation, floating-point arithmetic,
or platform-dependent behavior.

The streaming intra-picture decoder accepts an `InverseDctKernel` policy. Its
default is the portable scalar implementation, which remains the correctness
oracle. Production platform implementations live outside this `no_std` crate
and must produce exactly the same 64 samples for every input block. The policy
boundary also permits explicitly experimental kernels with their own tested
numerical contract; they must not silently replace the default. The retained
ESP32-P4 PIE implementation boundary is recorded in
`docs/ESP32P4_OPTIMIZATIONS.md`.

## Experimental two-round Q15 contract

The portable crate also contains an opt-in reference intended for a native
eight-lane signed-16-bit implementation. It independently rounds the same
Annex A basis to Q15. The horizontal pass shifts by 14 with nearest rounding,
leaving a Q1 signed-16-bit intermediate; the vertical pass shifts by 18,
which accounts for that Q1 scale, the second Q15 factor, and the transform's
factor of four. Both shifts round half values away from zero, and the final
result is saturated to `[-256, 255]`.

For any inverse-quantized input, the largest Q15 basis-row absolute sum is
173,136. The horizontal accumulator magnitude is therefore at most
`2048 * 173,136 = 354,582,528`; after the 14-bit shift and rounding, its
magnitude is at most 21,642 and fits `i16`. The vertical accumulator magnitude
is at most `21,642 * 173,136 = 3,747,009,312`, so the platform SIMD kernel uses
64-bit accumulator lanes before narrowing.

This changes the fixed-point contract: the Q15 basis approximation and the
intermediate rounding mean it is not bit-identical to the single-round Q22
oracle. Tests derive the Q15 table independently from the real-number formula
and compare 1,024 dense pseudorandom blocks against that formula with peak
error at most one. This is useful evidence, not a claim of complete IEEE Std
1180-1990 certification.

## Verification boundary

Independent tests derive a floating-point reference directly from the Annex A
formula without reusing the production basis or separable fixed-point path.
They cover the Annex A set of 4096 DC/coefficient-63 blocks, sparse basis inputs,
dense inputs, signed rounding, and both saturation limits. The separate Q15
test described above uses the same independent real-number oracle. Formal
certification against the complete IEEE Std 1180-1990 procedure is outside this
repository's current test-vector set and is not claimed by this note.
