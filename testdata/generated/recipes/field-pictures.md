# Literal field-picture streams

These project-authored fixtures are independently bit-packed from **ITU-T
H.262 (02/2000), second edition**. Relevant syntax is in clauses 6.2.2,
6.2.3, 6.2.3.1, 6.2.4, 6.2.5, and 6.2.5.1; field pairing and reconstruction
semantics are in 6.1.1.4.1, 6.3.3, 6.3.9, 6.3.10, 7.1, 7.6.1, 7.6.2.1,
7.6.3.5, 7.6.3.6, 7.6.7.3, and 7.6.7.4. Literal VLCs are transcribed from
Annex B Tables B.1, B.2, B.4, B.9 through B.14. Fixture code does not import
production parsers, tables, or reconstruction helpers.

## `field-i-i-16x32.hex`

- Main Profile/Main Level, 4:2:0, interlaced sequence, 16 by 32 visible and
  coded luma samples.
- One top I field followed immediately by one bottom I field. Both use temporal
  reference zero and satisfy the field-only flag constraints.
- Each field has one slice and one intra macroblock in field coordinates.
- Every block has a zero DC differential followed by EOB, so the independently
  expected complete frame has 512 visible luma samples and 128 samples in each
  chroma plane, all equal to 128.
- The pair produces one complete coded I frame, one allocation, one freeze,
  and one frame event; neither coded field is independently published.

The integration fixture builder in
`crates/mpeg2/tests/field_picture_fixture_support/mod.rs` uses the same literal
recipe to exercise both parity orders, all legal and illegal pair types,
field-only flags, pair boundaries, temporal-reference policy, simple predicted
fields, current-first-field self-reference, 16x8 prediction, multiple field
slice rows, missing-tail coverage, selector-timed missing references, valid
dual-prime arithmetic, forbidden I/P and B dual-prime uses, and
no-intervening-B enforcement. It remains independent of production algorithms.

## `field-i-i-concealment-16x32.hex`

- Both I fields set `concealment_motion_vectors = 1` and use forward `f_code`
  values one while retaining unused backward values fifteen.
- Each intra macroblock carries its own parity as
  `motion_vertical_field_select`, zero horizontal and vertical motion-code
  values, and a one marker bit before the independently packed neutral blocks.
- In intact decoding the vector is reconstructed only for PMV continuity and
  discarded. No reference is selected and all 768 visible samples remain 128.

The stream was validated without inspecting external codec source:

- executable: `/opt/homebrew/bin/ffmpeg`;
- version: `ffmpeg version 8.1.1 Copyright (c) 2000-2026 the FFmpeg developers`;
- executable SHA-256:
  `29a7b15655bd9fe03c924700291acea7237802b93881b471fd4d715190fdc33`;
- encoded input SHA-256:
  `400785016dcd4fd3fc854180de4b9776f02441b1f18c8a19f449f0d4d7a19103`;
- exact decode command:
  `/opt/homebrew/bin/ffmpeg -hide_banner -nostdin -loglevel error -threads 1 -i /private/tmp/dvd-p4-field-concealment-oracle.MFgOu4/input.m2v -map 0:v:0 -an -sn -dn -fps_mode passthrough -pix_fmt yuv420p -f rawvideo -y /private/tmp/dvd-p4-field-concealment-oracle.MFgOu4/reference.yuv`;
- `-flags:v +bitexact` was not used;
- outcome: exit status zero, one 16x32 YUV420 frame, 768 bytes, SHA-256
  `7f3e5e4e65eca4390e9242558012bc9bdad133d7ac9f6aed53fa156a2288f73b`;
- project comparison command:
  `cargo run -p dvd-p4-host --locked -- compare-m2v /private/tmp/dvd-p4-field-concealment-oracle.MFgOu4/input.m2v /private/tmp/dvd-p4-field-concealment-oracle.MFgOu4/reference.yuv`;
- comparison outcome: one frame, zero differing samples in Y, Cb, and Cr.

The temporary elementary stream and decoded derivative were deleted after the
record was captured; neither is checked in.

## I/I black-box validation record

The checked-in stream was validated without inspecting external codec source:

- executable: `/opt/homebrew/bin/ffmpeg`;
- version: `ffmpeg version 8.1.1 Copyright (c) 2000-2026 the FFmpeg developers`;
- executable SHA-256:
  `29a7b15655bd9dfe03c924700291acea7237802b93881b471fd4d715190fdc33`;
- encoded input SHA-256:
  `ef28594fe6e93c554001dc890b608f1e4eb50cbfca8e2fc77b9230b5fb65207d`;
- exact decode command:
  `/opt/homebrew/bin/ffmpeg -hide_banner -nostdin -loglevel error -threads 1 -i /private/tmp/dvd-p4-field-oracle.35GXoD/input.m2v -map 0:v:0 -an -sn -dn -fps_mode passthrough -pix_fmt yuv420p -f rawvideo -y /private/tmp/dvd-p4-field-oracle.35GXoD/reference.yuv`;
- `-flags:v +bitexact` was not used;
- outcome: exit status zero, one 16x32 YUV420 frame, 768 bytes, SHA-256
  `7f3e5e4e65eca4390e9242558012bc9bdad133d7ac9f6aed53fa156a2288f73b`;
- project comparison command:
  `cargo run -p dvd-p4-host --locked -- compare-m2v /private/tmp/dvd-p4-field-oracle.35GXoD/input.m2v /private/tmp/dvd-p4-field-oracle.35GXoD/reference.yuv`;
- comparison outcome: one frame, zero differing samples in Y, Cb, and Cr.

The temporary elementary stream and decoded derivative were deleted after the
record was captured; neither is checked in.

## `field-p-p-dual-prime-16x32.hex`

- The top-first I/I anchor has value 128 in its top field and 160 in its bottom
  field, including both 4:2:0 chroma planes.
- Both fields of the following P/P anchor use `field_motion_type = 11` with
  zero encoded horizontal and vertical vectors. Horizontal `dmvector` is zero.
  The top destination uses vertical `dmvector = +1`, cancelling `e = -1`; the
  bottom destination uses `dmvector = -1`, cancelling `e = +1`.
- The first predicted field therefore averages the old 128 and 160 fields to
  144. The second predicted field averages its old same-parity value 160 with
  the current first field value 144 to produce 152. Each value is visible in
  alternating Y, Cb, and Cr field rows.
- The independently derived frame hashes use these exact plane-major recipes:
  `perl -e 'for $plane ([16,32],[8,16],[8,16]) { ($w,$h)=@$plane; for $y (0..$h-1) { print chr($y % 2 ? 160 : 128) x $w } }' | /opt/homebrew/bin/openssl dgst -sha256`
  and
  `perl -e 'for $plane ([16,32],[8,16],[8,16]) { ($w,$h)=@$plane; for $y (0..$h-1) { print chr($y % 2 ? 152 : 144) x $w } }' | /opt/homebrew/bin/openssl dgst -sha256`.

The fixture was also decoded as a black box with:

`/opt/homebrew/bin/ffmpeg -hide_banner -nostdin -loglevel error -threads 1 -i /private/tmp/dvd-p4-dual-prime-oracle.uQgJ8z/input.m2v -map 0:v:0 -an -sn -dn -fps_mode passthrough -pix_fmt yuv420p -f rawvideo -y /private/tmp/dvd-p4-dual-prime-oracle.uQgJ8z/reference.yuv`

FFmpeg 8.1.1 at SHA-256
`29a7b15655bd9fe03c924700291acea7237802b93881b471fd4d715190fdc33`
decoded input SHA-256
`a282e1fbceeb1f6065aec2178b250d1c79376807c65575f383f8ee01ad20c532`
to two frames (1536 bytes) with SHA-256
`1b728556b8a46b1673ad2f79a7d8d845aa50a142a0dcdba96dcc37a96b62405b`.
`-flags:v +bitexact` was not used. The project comparison command
`cargo run -p dvd-p4-host --locked -- compare-m2v /private/tmp/dvd-p4-dual-prime-oracle.uQgJ8z/input.m2v /private/tmp/dvd-p4-dual-prime-oracle.uQgJ8z/reference.yuv`
reported two frames and zero differing samples in Y, Cb, Cr, and the combined
planes. The temporary input and decoded derivative are not checked in.
