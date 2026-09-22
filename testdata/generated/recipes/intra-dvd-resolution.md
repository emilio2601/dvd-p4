# DVD-resolution progressive intra oracle fixtures

## Normative and provenance basis

The supported syntax was checked against **ITU-T Recommendation H.262
(02/2000), second edition**, clauses 6.2.2.1, 6.2.2.3, 6.2.3, 6.2.3.1,
6.2.3.2, 6.2.4 through 6.2.6, 6.3.3, 6.3.5, 6.3.9 through 6.3.11,
6.3.16 through 6.3.18, and 7.1 through 7.6, plus Main Profile/Main Level
constraints in clause 8. The publication is external. See `docs/MPEG2.md` for
the clause map.

FFmpeg 8.1.1 generated the fixtures through its executable interface. No
implementation source was inspected.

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

`inspect-m2v` confirmed Main Profile/Main Level, progressive 4:2:0 I frame
pictures, frame DCT, normal scan, the default intra VLC table, 8-bit intra DC
precision, linear quantizer scale, and one slice per macroblock row.
