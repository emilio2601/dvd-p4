# MPEG-2 intra quantizer-matrix downloads

## Normative basis

This slice is derived from **ITU-T Recommendation H.262 (02/2000), second
edition**, clauses 6.2.2.1, 6.2.3.2, 6.3.3, 6.3.11, 7.3.1, and 7.4.1 through
7.4.5, Figure 7-2, and Tables 7-4 through 7-6. The official publication remains external:
<https://www.itu.int/rec/T-REC-H.262-200002-S/en>.

The sequence-header load flag is followed by exactly 64 unsigned byte values.
Clause 6.3.11 requires the first intra value to be eight and forbids zero in
every position. Clause 7.3.1 defines matrix downloads in the default zigzag
scan regardless of the picture's scan control. Validation therefore occurs at
the transmitted value's exact stream position, after which the values are
placed into a fixed 64-byte raster-order matrix matching the coefficient array.
An absent sequence load flag selects the normative default matrix because each
sequence header resets the matrix state before applying an optional download.

The picture-level `quant_matrix_extension()` follows its picture-coding
extension and precedes picture data. A common intra download replaces the
current 4:2:0 intra matrix for that picture and persists for later pictures
until another download or sequence-header reset. Repeated extensions before the
first slice are bounded state replacements, so the final signalled common intra
matrix is effective.

This bounded subset still reads and validates a signalled common non-intra
matrix. It then ignores those weights because they cannot affect an I picture;
future inter-picture support will need to retain and apply them. Separate
chroma load flags are rejected as malformed for the accepted 4:2:0 sequence,
as required by clause 6.3.11.

## Decode-state and kernel boundary

The validated matrix is copied into persistent sequence decode state and
snapshotted in the active complete-picture state. A picture-level update
replaces both copies before slices begin. Slice reconstruction borrows that
immutable value for every block. The caller still owns the sole frame
allocation; matrix support introduces no allocation, I/O, platform policy, or
unbounded state.

The portable inverse-quantization loop accepts a validated raster-order matrix
as an explicit input. The default API delegates to the same loop with the
normative default value. Future SIMD or DSP implementations can use this
matrix-aware function boundary and must continue to be checked against the
scalar result, including signed division, saturation, and mismatch control.
