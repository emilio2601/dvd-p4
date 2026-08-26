# MPEG-2 visible-frame hashing

## Format and algorithm basis

Component definitions and plane geometry are derived from **ITU-T
Recommendation H.262 (02/2000), second edition**, clauses 6.1.1.2, 6.1.1.8,
and 6.1.3. The canonical digest order is the project contract in
`docs/TESTING.md`. The official H.262 publication remains external:
<https://www.itu.int/rec/T-REC-H.262-200002-S/en>.

The digest algorithm is SHA-256 as specified by **NIST FIPS 180-4**, *Secure
Hash Standard*. The publication remains external:
<https://doi.org/10.6028/NIST.FIPS.180-4>.

The `mpeg2` crate uses RustCrypto `sha2` 0.11 with default features disabled.
That configuration preserves the crate's `no_std` boundary and needs no output
allocation.

## Canonical byte sequence

One frame digest covers exactly this byte sequence:

1. visible Y samples, row by row from top to bottom;
2. visible Cb samples in the same row order;
3. visible Cr samples in the same row order.

Samples within a row are ordered left to right. Each 8-bit sample contributes
one byte. For accepted 4:2:0 pictures, visible chroma width and height are half
the visible luma dimensions. Frame-layout strides and plane offsets locate the
first visible sample of each row.

Macroblock rounding remains an allocation and reconstruction detail. Columns
to the right of the visible width, rows below the visible height, and any other
stride padding never enter the hash. No separators, dimensions, plane labels,
or presentation metadata are inserted into the SHA-256 input; those values are
reported beside the digest.

## Integration boundary

Hashing is an explicit operation on a completed borrowed frame. The streaming
decoder does not hash automatically, so platforms can measure reconstruction
with hashing enabled or disabled and can later choose a lighter diagnostic
without changing codec reconstruction.
