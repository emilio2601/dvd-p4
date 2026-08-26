# DVD-resolution progressive intra oracle fixtures

## Normative and provenance basis

The supported syntax was checked against **ITU-T Recommendation H.262
(02/2000), second edition**, clauses 6.2.2.1, 6.2.2.3, 6.2.3, 6.2.3.1,
6.2.3.2, 6.2.4 through 6.2.6, 6.3.3, 6.3.5, 6.3.9 through 6.3.11,
6.3.16 through 6.3.18, and 7.1 through 7.6, plus Main Profile/Main Level
constraints in clause 8. The publication remains external through
`docs/MPEG2_REFERENCES.md`.

FFmpeg was used only through its executable interface as a black-box generator
and decoder oracle under `docs/PROVENANCE.md`. No implementation source was
inspected. The executable was `/opt/homebrew/bin/ffmpeg` version 8.1.1 with
SHA-256 `29a7b15655bd9dfe03c924700291acea7237802b93881b471fd4d715190fdc33`.

## Generation

The NTSC fixture was generated with:

```sh
/opt/homebrew/bin/ffmpeg -hide_banner -loglevel error \
  -f lavfi -i testsrc2=size=720x480:rate=30000/1001 -frames:v 3 \
  -an -pix_fmt yuv420p -c:v mpeg2video -profile:v main -level:v main \
  -g 1 -bf 0 -b:v 6000k -maxrate:v 9000k -bufsize:v 1835008 \
  -f mpeg2video -y testdata/generated/streams/intra-720x480-ntsc.m2v
```

The PAL fixture changes the source to `testsrc2=size=720x576:rate=25` and the
output to `intra-720x576-pal.m2v`; all other arguments are identical. FFmpeg's
elementary-stream muxer did not emit a terminal sequence end, so the normative
bytes `00 00 01 b7` were appended to each output. This transformation and its
effect are fully stated rather than attributed to the generator.

The final stream SHA-256 values are:

- NTSC: `a3805b1dfc597c5e5daee6f75da807af36d917c35b94af8a8c30cdd1cd07120a`
- PAL: `df3f55f1a57b3f33d9ae7ea3283c4426c58b521142c309b95d7f4eb7d150e4d4`

`inspect-m2v` confirmed Main Profile/Main Level, progressive 4:2:0 I frame
pictures, frame DCT, normal scan, the default intra VLC table, 8-bit intra DC
precision, linear quantizer scale, and one slice per macroblock row.

## Oracle comparison

Each fixture was decoded to disposable raw YUV with the exact command recorded
in its manifest, then compared with the release host decoder. The raw output is
ignored under `testdata/oracle-cache/`; only its digest and the aggregate
per-plane comparison report are retained. Both comparisons decoded three
complete frames. Every differing sample had absolute error one; complete
metrics are checked in under `testdata/expected/`.
