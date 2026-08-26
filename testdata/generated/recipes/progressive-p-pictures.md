# Progressive P-picture conformance fixtures

## Normative and provenance basis

These fixtures validate the progressive P-picture subset against **ITU-T
Recommendation H.262 (02/2000), second edition**, clauses 6.2.3 through
6.2.6, 6.3.10 through 6.3.11, 6.3.17 through 6.3.18, 7.2 through 7.6.8,
and Annex B Tables B.1, B.3, B.9, B.10, and B.14. Main Profile/Main Level
constraints use clause 8. The publication remains external through
`docs/MPEG2_REFERENCES.md`.

FFmpeg was used only through its executable interface as a black-box generator
and decoder oracle under `docs/PROVENANCE.md`. No implementation source was
inspected. The executable was `/opt/homebrew/bin/ffmpeg` version 8.1.1 with
SHA-256 `29a7b15655bd9dfe03c924700291acea7237802b93881b471fd4d715190fdc33`.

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
and Cr retains 120, 128, 120, 120. The exact P-frame SHA-256 is
`6179a3b3fd67e322e87f2b5ab9b7b6d498b50b7984f7f815bf08be737f72800f`.
It was constructed independently with OpenSSL 3.6.2
(`/opt/homebrew/bin/openssl`, binary SHA-256
`eeda83433814f804ccf24e07056a583be0c2b177a8aff655bb11b889a23812f6`):

```sh
perl -e 'for (1..16) { print chr(100) x 15, chr(114) x 2, chr(128) x 15 } print chr(100) x 16, chr(107), chr(114) x 15; print chr(100) x (15 * 32); for $r (0..15) { print chr(110) x 8, chr($r < 8 ? 128 : 110) x 8 } for $r (0..15) { print chr(120) x 8, chr($r < 8 ? 128 : 120) x 8 }' | /opt/homebrew/bin/openssl dgst -sha256
```

FFmpeg independently decoded both frames to the same 3,072 bytes and digest as
the portable decoder.

## Encoder interoperability fixture

`progressive-p-64x32-ipp.hex` was generated as a binary elementary stream with:

```sh
/opt/homebrew/bin/ffmpeg -hide_banner -loglevel error \
  -f lavfi -i testsrc2=size=64x32:rate=25 -frames:v 3 \
  -an -pix_fmt yuv420p -c:v mpeg2video -profile:v main -level:v main \
  -g 3 -bf 0 -b:v 1000k -maxrate:v 2000k -bufsize:v 1835008 \
  -f mpeg2video -y /tmp/dvd-p4-progressive-p-probe.m2v
```

The base binary SHA-256 was
`306cd05be1edcce82381fa79eefc02cbe67320253a810d4c1332976a4ebe3d31`.
It was represented as lowercase hexadecimal with `xxd -p -c 12`; because the
elementary-stream muxer omitted a terminal boundary, the normative bytes
`00 00 01 b7` were appended as the final hexadecimal line. The decoded final
stream SHA-256 is
`423c6ac9dc2f94924410b481e16f4cbe239ea08759099e9ed63376ac4ec61f9e`.
Independent header inspection found one I and two P progressive frame pictures,
`frame_pred_frame_dct=1`, forward `f_code` values one on P pictures, and two
slices per picture.

The exact oracle commands are recorded in the manifests. FFmpeg produced three
tightly packed visible 64x32 YUV420 frames. Against those 9,216 samples, the
portable decoder differs at 75 samples and every absolute difference is one.
The complete per-plane report is retained under `testdata/expected/`; no raw
decoded derivative is tracked.
