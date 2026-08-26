# Tiny progressive intra-picture fixture family

These elementary streams were independently hand-assembled from ITU-T H.262
(02/2000), clauses 6.1.2 through 6.1.2.2, 6.2.2.1, 6.2.2.3, 6.2.3,
6.2.3.1, 6.2.3.2, 6.2.3.7, 6.2.4 through 6.2.6, 6.3.11,
6.3.16 through 6.3.18, and 7.1 through 7.6, including Table 7-6, plus
Annex B Tables B.1, B.2, and B.12 through B.14.
The packing did not call production code or reuse production VLC tables.

All streams signal Main Profile/Main Level, progressive 4:2:0, I pictures,
frame DCT, normal scan, the default intra VLC table, and 8-bit intra DC
precision. Except for the custom-matrix fixtures described below, they use
default matrices and linear quantizer scale. Sequence and picture headers use
the same values except for the stated 16x16 or 32x32 dimensions. Except for the
documented AC coefficients, complete macroblocks contain only DC coefficients
followed by EOB.

## Valid 16x16 picture

`intra-16x16-gray.hex` contains one row, one slice, and one macroblock. All
component DC differentials are zero after the slice reset value 128. The entire
allocated Y, Cb, and Cr planes therefore contain sample value 128.

## Valid 16x16 picture with a custom intra matrix

`intra-16x16-custom-matrix.hex` was independently packed from the same syntax
clauses plus clauses 6.3.11, 7.3.1, and 7.4. Its sequence header transmits a
matrix in default-zigzag order with weights 8, 32, then sixty-two values of 16.
Thus raster coefficient `(u=1,v=0)` has weight 32. The first luma block carries
a run-zero escape coefficient with level 100 at that position and uses linear
quantizer scale 2. Independent application of clause 7.4 reconstructs that AC
coefficient as 400. The inverse DCT gives the first eight values of its top
eight luma rows as `197 187 167 142 114 89 69 59`; all other Y, Cb, and Cr
samples are 128.

## Valid picture-level matrix and non-linear scale stream

`intra-16x16-picture-quantization.hex` contains two I pictures. The first
picture's `quant_matrix_extension()` transmits the common intra weights 8, 32,
then sixty-two values of 16 in default-zigzag order; all other matrix load flags
are zero. The second picture has no matrix extension, exercising persistence of
the picture-level update. Both picture-coding extensions select non-linear
quantizer scale, and both slices use scale code 25, whose Table 7-6 scale is 64.

Each picture's first luma block carries an independently packed run-zero escape
level 4 at raster coefficient `(u=1,v=0)`. Clause 7.4 therefore reconstructs it
as `4 * 32 * 64 * 2 / 32 = 512`. Mismatch control adds coefficient 63 with
value one. Independent application of the inverse DCT gives rows 2 and 4
(zero-based) as `217 203 178 145 111 78 53 39`; the other six rows are
`217 203 178 146 110 78 53 39`. The other eight luma samples in those rows and
all other Y, Cb, and Cr samples are 128. The two temporal references are zero
and one. Packing used a fixture-local bit accumulator and literal syntax/VLC
values transcribed from the cited clauses; it did not call decoder code or use
production tables.

## Valid 32x32 picture

`intra-32x32-multislice.hex` contains four macroblocks in three slices:

| Slice | Row | Addresses | Y | Cb | Cr |
| --- | ---: | --- | --- | --- | --- |
| 1 | 0 | 0 | 100 | 110 | 120 |
| 2 | 0 | 1 | 128 | 128 | 128 |
| 3 | 1 | 2, 3 | 100, 100 | 110, 110 | 120, 120 |

The first and third slices encode first-block differentials of -28 for Y, -18
for Cb, and -8 for Cr. Zero differentials carry those predictors through the
remaining blocks and through address 3. Slice 2 starts a new slice at address 1
and uses zero differentials, proving that all three predictors reset to 128
rather than carrying values from slice 1.

## Valid 18x18 picture with coded padding

`intra-18x18-padded.hex` changes only the sequence dimensions of the valid
32x32 stream. Reconstruction still occupies four complete macroblocks in 32x32
Y and 16x16 Cb/Cr storage. The visible hash includes 18x18 Y and 9x9 samples
from each chroma plane; reconstructed samples in every remaining coded column
and row are excluded.

## Independent visible-hash oracle

Expected SHA-256 values were computed from the sample runs documented above,
without decoder output, using OpenSSL 3.6.2 (`/opt/homebrew/bin/openssl`, binary
SHA-256 `eeda83433814f804ccf24e07056a583be0c2b177a8aff655bb11b889a23812f6`).
The exact commands were:

```sh
perl -e 'print chr(128) x 384' | openssl dgst -sha256
perl -e '@r=(197,187,167,142,114,89,69,59); for (1..8) { print pack("C*", @r), chr(128) x 8 } print chr(128) x 256' | openssl dgst -sha256
perl -e '@a=(217,203,178,146,110,78,53,39); @b=(217,203,178,145,111,78,53,39); for $r (0..7) { @v=($r==2||$r==4)?@b:@a; print pack("C*", @v), chr(128) x 8 } print chr(128) x 256' | openssl dgst -sha256
perl -e 'for $r (0..31) { print chr(100) x 16, chr($r < 16 ? 128 : 100) x 16 } for $r (0..15) { print chr(110) x 8, chr($r < 8 ? 128 : 110) x 8 } for $r (0..15) { print chr(120) x 8, chr($r < 8 ? 128 : 120) x 8 }' | openssl dgst -sha256
perl -e 'for $r (0..17) { print chr(100) x 16, chr($r < 16 ? 128 : 100) x 2 } for $r (0..8) { print chr(110) x 8, chr($r < 8 ? 128 : 110) } for $r (0..8) { print chr(120) x 8, chr($r < 8 ? 128 : 120) }' | openssl dgst -sha256
```

They correspond respectively to the neutral 16x16, sequence custom-matrix
16x16, picture custom-matrix/non-linear 16x16, 32x32, and visible 18x18 byte
sequences. The stable visible-frame digests are recorded in
`testdata/expected/intra-visible.sha256`.

## Negative variants

- `intra-32x32-truncated-later-slice.hex` retains complete address 0, then ends
  the address-1 slice during its first luma AC VLC.
- `intra-32x32-malformed-later-slice.hex` retains complete address 0, then adds
  a one bit after the completed address-1 macroblock's start-code padding.
- `intra-32x32-coverage-gap.hex` omits address 1 and resumes at row 1.
- `intra-32x32-overlap.hex` reconstructs address 0 and then starts another
  slice at address 0.

Each file includes a sequence-end code so its intended slice failure is
distinguishable from truncating the elementary-stream container itself.
