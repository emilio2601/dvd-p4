# MPEG-2 sequence-header intra matrices

## Normative basis

This slice is derived from **ITU-T Recommendation H.262 (02/2000), second
edition**, clauses 6.2.2.1, 6.3.3, 6.3.11, 7.3.1, and 7.4.1 through 7.4.5,
Figure 7-2, and Tables 7-4 through 7-6. The official publication remains
external:
<https://www.itu.int/rec/T-REC-H.262-200002-S/en>.

The sequence-header load flag is followed by exactly 64 unsigned byte values.
Clause 6.3.11 requires the first intra value to be eight and forbids zero in
every position. Clause 7.3.1 defines matrix downloads in the default zigzag
scan regardless of the picture's scan control. Validation therefore occurs at
the transmitted value's exact stream position, after which the values are
placed into a fixed 64-byte raster-order matrix matching the coefficient array.
An absent load flag selects the normative default matrix because each sequence
header resets the matrix state before applying an optional download.

This bounded slice accepts only the sequence-header intra matrix used by both
luma and chroma intra blocks in 4:2:0 pictures. It still reads and validates a
signalled non-intra matrix before returning the existing typed unsupported
result. It does not parse or apply `quant_matrix_extension()` updates.

## Decode-state and kernel boundary

The validated matrix is copied into `SequenceParameters` and snapshotted in the
active complete-picture state. Slice reconstruction borrows that immutable
value for every block. The caller still owns the sole frame allocation; matrix
support introduces no allocation, I/O, platform policy, or unbounded state.

The portable inverse-quantization loop accepts a validated raster-order matrix
as an explicit input. The default API delegates to the same loop with the
normative default value. Future SIMD or DSP implementations can use this
matrix-aware function boundary and must continue to be checked against the
scalar result, including signed division, saturation, and mismatch control.
