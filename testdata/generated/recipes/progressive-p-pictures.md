# Progressive P-picture conformance fixtures

## Normative and provenance basis

These fixtures validate the progressive P-picture subset against **ITU-T
Recommendation H.262 (02/2000), second edition**, clauses 6.2.2.1, 6.2.3
through 6.2.6, 6.3.3, 6.3.10 through 6.3.11, 6.3.17 through 6.3.18,
7.2 through 7.6.8, and Annex B Tables B.1, B.3, B.9, B.10, and B.12 through
B.14. Main Profile/Main Level constraints use clause 8. The publication is
external. See `docs/MPEG2.md` for the clause map.

FFmpeg 8.1.1 generated the fixtures through its executable interface. No
implementation source was inspected.

## Independent motion fixture

`progressive-p-32x32-motion.hex` was hand-assembled independently of the
production decoder and its tables. Its first picture is the existing four-
macroblock DC-only I fixture. The second picture is P-coded with forward
`f_code` values one and two slices. Its four luma vectors in raster order are
`(+1,0)`, `(-1,0)`, `(0,0)`, and `(-1,-1)` in half-luma-sample units. The
second vector is encoded as a differential of `-2` after the first vector,
exercising PMV carry; the third begins a new slice and proves the PMV reset.

The reference luma plane is 100 in the left half, 128 in the upper-right
quadrant, and 100 in the lower-right quadrant. Independent application of
clause 7.6 gives these P-picture luma rows:

- rows 0 through 15: fifteen 100s, two 114s, then fifteen 128s;
- row 16: sixteen 100s, 107, then fifteen 114s;
- rows 17 through 31: thirty-two 100s.

Dividing each odd luma component by two with truncation toward zero produces
zero chroma vectors. Cb therefore retains quadrant values 110, 128, 110, 110,
and Cr retains 120, 128, 120, 120. This command constructs the expected
P-frame hash independently:

```sh
perl -e 'for (1..16) { print chr(100) x 15, chr(114) x 2, chr(128) x 15 } print chr(100) x 16, chr(107), chr(114) x 15; print chr(100) x (15 * 32); for $r (0..15) { print chr(110) x 8, chr($r < 8 ? 128 : 110) x 8 } for $r (0..15) { print chr(120) x 8, chr($r < 8 ? 128 : 120) x 8 }' | /opt/homebrew/bin/openssl dgst -sha256
```

## Motion residual and chroma-phase fixture

`progressive-p-32x32-fcode2.hex` reuses the independently packed quadrant I
picture and signals forward `f_code` values two on its P picture. Its vectors
in raster order are `(+2,0)`, `(-1,0)`, `(0,0)`, and `(-3,-3)`. The first
horizontal component encodes `motion_code=+1` with `motion_residual=1`; after
that predictor, the second encodes a differential of `-3`. The lower slice
resets PMV before the final negative vector. This covers conditional residual
bits, an integer-luma vector, negative odd floor division, and nonzero chroma
half-pixel phases.

Independent application of clause 7.6 produces the exact P-frame runs encoded
by this OpenSSL 3.6.2 hash command:

```sh
perl -e 'for (1..16) { print chr(100) x 15, chr(128), chr(114), chr(128) x 15 } print chr(100) x 17, chr(114), chr(128) x 14; print chr(100) x 17, chr(107), chr(114) x 14; print chr(100) x (14 * 32); for (1..8) { print chr(110) x 7, chr(119), chr(128) x 8 } print chr(110) x 8, chr(115), chr(119) x 7; print chr(110) x (7 * 16); for (1..8) { print chr(120) x 7, chr(124), chr(128) x 8 } print chr(120) x 8, chr(122), chr(124) x 7; print chr(120) x (7 * 16)' | /opt/homebrew/bin/openssl dgst -sha256
```

## Intra-in-P and persistent non-intra matrix fixture

`progressive-p-16x16-matrix-intra.hex` begins with the neutral 128 I picture.
Its first P picture downloads a common non-intra matrix containing 64 weights
of 24, then codes its only macroblock as intra with neutral DC values. Its
second P picture has no matrix extension and therefore proves persistence; it
uses implicit-zero prediction and pattern 60 with a positive run-zero,
level-one first coefficient in each luma block at linear quantizer scale code
three. Clause 7.4 reconstructs each DC residual coefficient as 13, already an
odd mismatch sum. The inverse DCT adds two to each luma sample while chroma has
no residual, producing luma 130 and chroma 128 throughout.

The final-frame hash was constructed independently with:

```sh
perl -e 'print chr(130) x 256, chr(128) x 128' | \
  /opt/homebrew/bin/openssl dgst -sha256
```

## Sequence-header matrix and chroma-residual fixture

`progressive-p-16x16-sequence-matrix-chroma.hex` begins with a neutral 128 I
picture and loads a common non-intra matrix of 64 weights of 30 directly from
the sequence header. Each of its three P pictures uses implicit-zero prediction,
linear quantizer scale code eight, coded-block pattern 63, and a positive
run-zero, level-one first coefficient in all four luma blocks and both chroma
blocks. The first P picture therefore connects the sequence-header matrix state
to pixel reconstruction in Y, Cb, and Cr.

For that picture, clause 7.4 reconstructs each DC coefficient as
`3 * 30 * 16 / 32 = 45`; its odd sum requires no mismatch adjustment, and the
DC-only inverse DCT adds six to every sample. The next P picture replaces the
common matrix through a picture-level quant-matrix extension with 64 weights of
10. Its corresponding coefficient is 15 and adds two. The final P picture has
no matrix extension and adds another two, proving persistence. All samples are
therefore respectively 128, 134, 136, and 138 in the four frames.

The complete output and final-frame hashes were constructed independently with
OpenSSL 3.6.2:

```sh
perl -e 'print chr(128) x 384, chr(134) x 384, chr(136) x 384, chr(138) x 384' | \
  /opt/homebrew/bin/openssl dgst -sha256
perl -e 'print chr(138) x 384' | /opt/homebrew/bin/openssl dgst -sha256
```

## Encoder interoperability fixture

`progressive-p-64x32-ipp.hex` was generated as a binary elementary stream with:

```sh
/opt/homebrew/bin/ffmpeg -hide_banner -loglevel error \
  -f lavfi -i testsrc2=size=64x32:rate=25 -frames:v 3 \
  -an -pix_fmt yuv420p -c:v mpeg2video -profile:v main -level:v main \
  -g 3 -bf 0 -b:v 1000k -maxrate:v 2000k -bufsize:v 1835008 \
  -f mpeg2video -y /tmp/dvd-p4-progressive-p-probe.m2v
```

It was represented as lowercase hexadecimal with `xxd -p -c 12`; because the
elementary-stream muxer omitted a terminal boundary, the normative bytes
`00 00 01 b7` were appended as the final hexadecimal line.
Independent header inspection found one I and two P progressive frame pictures,
`frame_pred_frame_dct=1`, forward `f_code` values one on P pictures, and two
slices per picture.

The host test checks coded order and decoded output against the manifest.
