# Audio formats

The portable `dvd-lpcm`, `ac3`, and `mp2` crates compile without `std`.
Platforms own I/O, allocation, clocks, and playback gain. The companion output
is 48 kHz stereo S16LE; local playback can also use mapped six-channel AC-3.
No DVD, player, or codec implementation source was used.

## DVD LPCM

`dvd-p4-dvd-lpcm` accepts one complete `private_stream_1` PES payload and an
optional 33-bit, 90 kHz PTS. It emits interleaved left/right signed 16-bit
little-endian PCM without allocation. It accepts substream IDs `0xa0..=0xa7`,
48 kHz, 16-bit, two channels, and zero reserved bits. An LPCM audio frame is
80 stereo samples: 320 bytes and 150 ticks at 90 kHz.

The DVD Specifications for Read-Only Disc, Part 3: Video Specifications,
Version 1.14 is unavailable. No Book clause is claimed. Substitute sources
(accessed 2026-09-07) are Courtier-Dutton, [Audio pack for LPCM](https://dvd.sourceforge.net/dvdinfo/lpcm.html);
[US 2008/0225658 A1](https://patents.google.com/patent/US20080225658A1/en),
[0006]–[0011], [0043], [0056]–[0071], [0090]–[0091], Figure 2;
[EP 0 855 715 A2](https://patents.google.com/patent/EP0855715A2/en),
Figures 5a and 8a–8c, Tables 11–12; [US 6,112,170](https://patents.justia.com/patent/6112170),
Figures 1A–1D; [US 5,838,874](https://patents.google.com/patent/US5838874A/en),
Figure 51B; and DVD-Audio Tools, [AOB file structure](https://dvd-audio.sourceforge.io/spec/aob.shtml),
“MPEG Syntax” and “LPCM Header.” ITU-T H.222.0 (10/2014) 2.4.3.6,
2.4.3.7, and 2.7.5 govern the PES PTS boundary.

| Payload offset | Field |
| ---: | --- |
| 0 | `substream_id`: high five bits `10100`, low three bits select 0–7 |
| 1 | number of audio frames whose first byte is in this payload |
| 2–3 | big-endian `first_access_unit_pointer` |
| 4 | emphasis, mute, reserved zero, five-bit frame number |
| 5 | two-bit width, two-bit rate, reserved zero, channels minus one |
| 6 | dynamic-range-control value |
| 7 onward | LPCM samples |

For a nonzero frame count, `first_audio_frame_offset = 3 + pointer` and
`continuation_bytes = pointer - 4`. One sample frame is left high/low, then
right high/low. The first accepted packet discards bytes before the pointed
sample. Later packets retain all audio bytes. The next 320-byte frame boundary
is `320 - (retained_bytes mod 320)`; zero phase means offset zero. Pointer and
count disagreement is reported but does not move this derived boundary. A
packet with no frame start expects pointer zero as a project rule. The first
pointer can be wrong without detection when payloads stay sample-aligned.

The first PTS anchors the pointed sample, or the first completed sample if the
pointer is unusable. Thereafter `time_720khz(sample) = unwrapped_pts_90khz * 8
+ (sample - anchor_sample) * 15`. Reject raw PTS at or above `2^33`, backward
modular distance at or above `2^32`, or a PTS that resolves outside its packet.
`Decoder::push_packet` validates header, PTS, arithmetic, and output capacity
before writing; an error leaves state and output unchanged. At most three
input bytes remain buffered. `finish` rejects a trailing partial sample. The
unavailable Book leaves the zero-frame pointer and discontinuous-PTS behavior
ambiguous; the project uses pointer zero and a continuous timeline.

Black-box corroboration used FFmpeg 8.1.1, mplex 2.2.1, and dvdauthor 0.7.2
on project-owned signals. Both mux paths reproduced 1,920,000 source PCM bytes
and zero-distance PTS. mplex wrote 957 phase-consistent packets. FFmpeg wrote
953 packets, reused header `a0 07 00 04 0c 01 80`, and triggered 940 header
reports on 952 continuation packets. Oracle commands, versions, and these
artifact SHA-256 values were recorded:

| Artifact | SHA-256 |
| --- | --- |
| `tone10.s16le` | `30dc3b578c1e8709cecbb0d0d80bd01f04424f245441e22f741439f39761fb6b` |
| `tone10.lpcm` | `eff0a0ad87641c748d476c9cce20f89f0db1c8a27de2dabbf3beded767417e07` |
| `tone10.m2v` | `08406fcf851d2d8d6ef05ea731e0805800c6d4c308b7eb72ffd6f6cc57f28f49` |
| `mplex_av.mpg` | `95a127a0f9ab5ee6ac0670570d5c0afa6280b2c6903563e06a068abdcb0efc5c` |
| `ff_av.mpg` | `fa88e530898732583f62d439fb38b7096977ab2e0d2e74f4529c670da4c98c04` |
| mplex/FFmpeg `VTS_01_1.VOB` | `6914c7433dc24d0df9c419cc1392c4471e6d870db815ab1ce5b9c87f7c3c7edd` / `5f4b6fcd420c7fd2e0cdbf7e8df9d2f8f528a40bb24138c2363ee90647f33af6` |

## AC-3

`dvd-p4-ac3` returns native-channel interleaved `f32` PCM: 1,536 samples per
channel per frame. `FrameHeader::parse` reads six bytes; `Frame::parse` returns
a borrowed frame; `Decoder::decode_frame` checks both CRC regions and all six
blocks before it commits output or persistent state. Maximum frame size is
3,840 bytes. Accepted rates are 32, 44.1, and 48 kHz; bit-stream versions
0–8 are accepted. Enhanced AC-3 and reduced-rate extensions are rejected.
The caller removes PES headers and retains partial frames. Reset after a seek,
discontinuity, rate change, or layout change. A frame starts with zero overlap.

The frame prefix follows [ETSI TS 102 366 V1.3.1 (2014-08)](https://www.etsi.org/deliver/etsi_ts/102300_102399/102366/01.03.01_60/ts_102366v010301p.pdf),
4.3.1, 4.3.2, 4.4.1.1–4.4.1.4, 4.4.2.1–4.4.2.2. Decode follows
[ETSI TS 102 366 V1.4.1 (2017-09)](https://www.etsi.org/deliver/etsi_ts/102300_102399/102366/01.04.01_60/ts_102366v010401p.pdf):
4.3.2–4.3.3 and 4.4.2–4.4.3 (blocks); 6.1.2–6.1.3 (exponents);
6.2.2.1–6.2.2.7 and 6.2.3 (allocation); 6.3.2–6.3.5 (mantissas, dither);
6.4.2–6.4.3 and 4.4.3.9 (coupling); 6.5.2–6.5.3 (rematrix);
6.9.4.1–6.9.4.2 (transform); 6.10.1–6.10.2 (CRC); Annex D.1.2 (BSI).

Supported syntax includes exponent strategies, grouped mantissas, coupling,
phase flags, rematrixing, delta allocation, block switching, and LFE. Optional
BSI and dynamic-range fields preserve bit alignment. Native PCM is clipped to
[-1,1]; dialogue normalization, compression, and downmix are caller policy.
Full-bandwidth channel order by `acmod` is 0 Ch1/Ch2; 1 C; 2 L/R; 3 L/C/R;
4 L/R/S; 5 L/C/R/S; 6 L/R/Ls/Rs; 7 L/C/R/Ls/Rs. LFE is last. This differs
from WAV order for some layouts. Workspace is under 80 KiB, persistent state
under 13 KiB, and output needs at most 9,216 `f32` values. No codec allocation
or unsafe code occurs.

The scalar reference uses an unnormalized radix-2 inverse FFT; the retained
direct sum checks every coefficient in both block modes and long/short overlap.
The default transform uses `f64`. The P4 enables `f32-synthesis`, which must
stay within 1/131072 peak PCM error and 4e-6 overlap error against the direct
`f64` sum over the recorded 2,048-block test set. Dither is independent and
deterministic, so it need not match another decoder. The generated `mono48`
and `stereo44` frames have valid CRCs and oracle PCM even though blocks 0–1
cross the clause 4.5 encoder 5/8 boundary; the decoder checks complete-frame
bounds instead of rejecting them. Fixture identities, commands, and digests
are in `testdata/ac3/manifest.json` and the manual fixture manifests.

DVD AC-3 substreams use the first four bytes of a `private_stream_1` payload.
IDs and fields are supported by Courtier-Dutton’s [DVD audio header](https://dvd.sourceforge.net/dvdinfo/lpcm.html)
and [US6278838B1](https://patents.google.com/patent/US6278838B1/en), Figure 2
(accessed 2026-09-18); pointer origin `payload_offset = 3 + pointer` is a
project inference checked with generated mux output. The first complete frame
needs PTS. Later timestamps must match 1,536-sample steps within one 90 kHz
tick, including 33-bit wrap. A packet without a frame start has no PTS. An
incomplete tail is allowed only at a selected chapter cut, and is reported.
Playback downmix uses ETSI V1.4.1 4.4.2.4, 4.4.2.5, 4.4.2.8, 6.6, and 6.8.1:
Lo/Ro coefficients, constant headroom, dialogue gain, rounded S16LE, no LFE
or compression. A selected DVD track must be 48 kHz and at most six channels.

Local six-channel output orders FL, FR, FC, LFE, SL, SR. It requires an exact
48 kHz six-channel device format and a speaker map; otherwise it falls back to
stereo. On macOS the host reads the selected device’s CoreAudio preferred
channel layout and accepts one of each position. Other platforms require
`--speaker-map FL,FR,FC,LFE,SL,SR`; `--stereo` forces downmix. CPAL 0.18.2
reports channel count, format, and rate but no speaker positions
([API](https://docs.rs/cpal/0.18.2/cpal/struct.SupportedStreamConfig.html),
accessed 2026-09-18). The CoreAudio mapping uses macOS SDK 15.5
`kAudioDevicePropertyPreferredChannelLayout` and
`kAudioFormatProperty_ChannelLayoutForTag/Bitmap`. No AC-3 bitstream
passthrough is provided. The P4 link remains stereo S16LE.

```sh
cargo run --release -p dvd-p4-host --bin decode-ac3 -- input.ac3 output.f32
python3 tools/ac3/generate-fixtures.py
python3 tools/ac3/manual-fixture.py
cargo test -p dvd-p4-ac3 --locked
```

The decoder command writes native-order `f32le` and rejects an existing output
path. It does not route PES, apply gains, or play a device.

## MPEG-1 Layer II

`dvd-p4-mp2` returns interleaved `f32` PCM: 1,152 samples per channel per
frame. It accepts mono, stereo, joint stereo, and dual channel at 32, 44.1,
and 48 kHz. `FrameHeader::parse` reads four bytes; `Frame::parse` borrows a
complete frame; `Decoder::decode_frame` validates syntax and optional CRC
before changing output or history. The maximum frame is 1,729 bytes. Output
needs 1,152 values for mono or 2,304 for two channels; persistent state and
workspace each use under 9 KiB. Reset on seek, discontinuity, sample-rate, or
channel-count change. Bitrate and stereo-mode changes retain history.

The basis is ISO/IEC 11172-3:1993, first edition, 1993-08-01:
2.4.1.3/2.4.2.3 (headers); 2.4.1.6/2.4.2.6/2.4.3.3.1–2.4.3.3.4
(allocation and samples); 2.4.3.1, Figure A.9, Table B.5 (CRC);
2.4.3.3.5, Figure A.2 (synthesis); Tables B.1, B.2a–B.2d, B.3, B.4
(constants). The [public ISO mirror](https://previewnorm.com/iec/ISO%20IEC%2011172-3-1993%20PDF.pdf)
has OCR errors. Allocation ranges and constants were checked against
[ETSI TS 103 466 V1.1.1 (2016-10)](https://www.etsi.org/deliver/etsi_ts/103400_103499/103466/01.01.01_60/ts_103466v010101p.pdf),
5.2.3, 5.2.7 Tables 4–5, 5.2.8, 5.3.1, 5.4.1, B.2, C.1. DAB framing and its
extra CRC are not used. The synthesis window uses
`D[i] = round(C[i] * 2^21) / 2^16` from ETSI Table C.1, agreeing with readable
ISO Table B.3 values.

Reject free format, other MPEG versions/layers, forbidden bitrate/mode pairs,
emphasis, invalid quantizers, CRC failures, and truncation. Emphasis needs a
de-emphasis filter, which is not implemented. CRC covers the header suffix,
allocation, and scale-factor selection, not the full frame. Ancillary bits are
ignored. Output clips to [-1,1]; synthesis history does not. No filter-delay
trim or flush tail is added. No DVD PES routing or `play-dvd` integration is
provided. Fixture commands and digests are in `testdata/mp2/manifest.json`.
Manual streams cover all 17 quantizer classes and four scale-factor selection
modes. Oracle comparison allows RMS below 2e-6 and peak below 2e-5; this is a
floating-point regression bound, not a conformance claim.

```sh
cargo run --release -p dvd-p4-host --bin decode-mp2 -- input.mp2 output.f32
python3 tools/mp2/generate-fixtures.py
cargo test -p dvd-p4-mp2 --locked
```

The command accepts an elementary stream only, writes mono or left/right
`f32le`, and rejects an existing output path. It does not search for sync or
skip ID3 tags.
