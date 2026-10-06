# Audio formats

Portable `dvd-lpcm`, `ac3`, `mp2`, and `dts` crates use `no_std`.
Platforms own I/O, allocation, clocks, and gain. P4 sends 48 kHz S16LE
for AC-3, DTS Core, and MP2; LPCM keeps its source rate and width.
A six-channel AC-3, DTS Core, or LPCM source uses six-channel output with
a compatible host format and speaker map; other P4 routes use stereo.
Local playback also maps AC-3 and DTS Core to six channels.

The [PCM link](COMPANION.md) accepts 44.1, 48, or 96 kHz, one to eight
channels, and S16LE or S24LE. The host opens the exact rate and channel
count and preserves S24 precision in 32-bit or floating-point output.
A 20-bit source uses S24LE with four zero low bits. Stereo LPCM output
folds center and LFE to both sides and surrounds to their side with
fixed-point weights.

## DTS Core

`dvd-p4-dts` accepts 16-bit big-endian, 48 kHz DTS Core frames up to
16,384 bytes, with 256–4,096 samples per channel; termination frames may
hold fewer. The packet reader joins PES fragments and keeps first-frame
PTS. IFO mode 6 maps to `0x88..=0x8f`. Scalar decode handles direct, block,
and Huffman codes; ADPCM, VQ, joint and sum/difference subbands; 32-band
synthesis; and LFE. The host emits S16LE for arrangements 0–15 with matching
IFO count and removes termination deficit samples. `f32-synthesis` selects
P4's `f32` synthesis; the host defaults to `f64`. P4 uses PSRAM and gives PCM priority.

IFO accepts one to eight speakers (ETSI Table 5-4). Six-channel mapping
splits speakers across two positions at −3 dB each. Dialogue/primary gains
precede S16 clipping; sample format determines inferred LFE scale.
`crates/dts/src/vq_tables.rs` follows the [provenance exception](PROVENANCE.md).

Source: [ETSI TS 102 114 V1.4.1 (2012-09)](https://www.etsi.org/deliver/etsi_ts/102100_102199/102114/01.04.01_60/ts_102114v010401p.pdf),
5.2–5.5, Tables 5-1–5-7, 5-21, 5-24, 5-26, 5-28–5-29, Annexes
C.2.1–C.2.6 and D.1–D.3, D.5, D.8, D.10.1–D.10.2. Four D65 codewords
and D129 symbol +37 use [V1.2.1 (2002-12)](https://multimedia.cx/mirror/dts2.pdf),
D.5.11–D.5.12. `tools/dts/generate-fixtures.sh` and
`tools/dts/generate-feature-frames.py` create test frames. Commands and
versions are in `testdata/dts/manifest.json` and
`testdata/dts/feature-manifest.json`. `sh tools/dts/compare-pcm.sh` compares
PCM with FFmpeg. `python3 tools/dts/generate-dvd.py` creates
`work/dts-dvd/dts.iso`; test with `target/release/dvd-p4-host decode-dvd
work/dts-dvd/dts.iso` or `play iso:work/dts-dvd/dts.iso`.

DVD packet sources (accessed 2026-09-29) are Courtier-Dutton,
[IFO Audio Attributes](https://dvd.sourceforge.net/dvdinfo/ifo.html);
[US 6,278,838 B1](https://patents.google.com/patent/US6278838B1/en), Figure 2;
[EP 1 278 195 A2](https://patents.google.com/patent/EP1278195A2/en), Table 21,
Notes 1–3; and [EP 1 280 157 A2](https://patents.google.com/patent/EP1280157A2/en),
Table 1, Figure 8A. These define IFO coding, substream IDs, frame counts, and pointers.
Generated VOBs confirm nonzero pointer origin `3 + pointer`. Continuations
may point to payload end or use pointer zero.

## DVD LPCM

`dvd-p4-dvd-lpcm` accepts caller-delimited `private_stream_1` PES payloads
with optional 33-bit, 90 kHz PTS: substreams `0xa0..=0xa7`, 48 or 96 kHz,
16/20/24 bits, one to eight channels, at most 6.144 Mbit/s. Output is
interleaved S16LE for 16-bit input, S24LE for 20/24-bit input with four zero
low bits for 20-bit samples. Each DVD audio frame spans 150 PTS ticks:
80 samples at 48 kHz or 160 at 96 kHz.

The [DVD-Book exception](PROVENANCE.md) applies to the unavailable DVD
Specifications for Read-Only Disc, Part 3: Video Specifications, Version
1.14. Substitutes
(accessed 2026-09-07) are Courtier-Dutton,
[Audio pack for LPCM](https://dvd.sourceforge.net/dvdinfo/lpcm.html);
[US 2008/0225658 A1](https://patents.google.com/patent/US20080225658A1/en),
[0006]–[0011], [0043], [0056]–[0071], [0090]–[0091], Figure 2;
[EP 0 855 715 A2](https://patents.google.com/patent/EP0855715A2/en),
Figures 5a, 8a–8c, Tables 11–12; [US 6,112,170](https://patents.justia.com/patent/6112170),
Figures 1A–1D; [US 5,838,874](https://patents.google.com/patent/US5838874A/en),
Figure 51B; and [DVD-Audio Tools](https://dvd-audio.sourceforge.io/spec/aob.shtml),
“MPEG Syntax” and “LPCM Header.” H.222.0 (10/2014) 2.4.3.6–2.4.3.7,
2.7.5 govern PES PTS.

| Payload byte | Field |
| ---: | --- |
| 0 | substream ID: high five bits `10100`, low three select 0–7 |
| 1 | count of audio frames starting in this payload |
| 2–3 | big-endian `first_access_unit_pointer` |
| 4 | emphasis, mute, reserved zero, five-bit frame number |
| 5 | two-bit width, two-bit rate, reserved zero, channels minus one |
| 6 | dynamic-range value |
| 7 onward | packed channel samples |

A 20/24-bit packing group holds two sample times: high 16-bit words,
then low nibbles or bytes (US 6,112,170, Figures 1C–1D). The decoder keeps
partial groups between PES packets.

For nonzero count, `first_audio_frame_offset = 3 + pointer` and
`continuation_bytes = pointer - 4`. The first packet starts at the pointed
sample; later packets keep all audio. The next boundary is frame byte length
minus retained byte phase, or offset zero at zero phase. A pointer/count
conflict reports the fixed derived boundary. Zero frame starts require
pointer zero by project rule.

The first PTS anchors the pointed or first completed sample:
`time_720khz(sample) = unwrapped_pts_90khz*8 +
floor((sample-anchor_sample)*720000/sample_rate)`. At 96 kHz, the 720 kHz
clock rounds half-ticks down. PTS must be below `2^33`, have backward modular
distance below `2^32`, and lie in its packet. `push_packet` checks header,
PTS, arithmetic, and output capacity before writing; errors keep state and
output. It buffers at most 47 bytes; `finish` rejects a partial packing group.

## AC-3

`dvd-p4-ac3` returns native-channel interleaved `f32`, 1,536 samples per
channel. `FrameHeader::parse` reads six bytes; `Frame::parse` borrows a frame;
`decode_frame` checks both CRC regions and six blocks before commit.
Frames are at most 3,840 bytes, at 32/44.1/48 kHz, bit-stream versions 0–8.
The parser rejects Enhanced AC-3 and reduced-rate extensions. The caller
joins PES fragments and resets on seek, discontinuity, rate, or layout
change. Each frame starts with zero overlap.

Header syntax follows [ETSI TS 102 366 V1.3.1 (2014-08)](https://www.etsi.org/deliver/etsi_ts/102300_102399/102366/01.03.01_60/ts_102366v010301p.pdf),
4.3.1–4.3.2, 4.4.1.1–4.4.1.4, 4.4.2.1–4.4.2.2. Decode follows
[V1.4.1 (2017-09)](https://www.etsi.org/deliver/etsi_ts/102300_102399/102366/01.04.01_60/ts_102366v010401p.pdf):
4.3.2–4.3.3, 4.4.2–4.4.3, 6.1.2–6.1.3, 6.2.2.1–6.2.2.7,
6.2.3, 6.3.2–6.3.5, 6.4.2–6.4.3, 4.4.3.9, 6.5.2–6.5.3,
6.9.4.1–6.9.4.2, 6.10.1–6.10.2, Annex D.1.2. These cover blocks,
exponents, allocation, mantissas, coupling, rematrix, transform, and CRC.

Decode handles block switching, LFE, optional BSI, and dynamic range.
PCM clips to [-1,1]; callers apply gain/downmix. Full-bandwidth `acmod`
order: 0 Ch1/Ch2; 1 C; 2 L/R; 3 L/C/R; 4 L/R/S; 5 L/C/R/S; 6 L/R/Ls/Rs;
7 L/C/R/Ls/Rs; LFE last. Workspace <80 KiB, state <13 KiB, output at most
9,216 `f32` values.

The scalar radix-2 inverse FFT uses `f64` on host and `f32-synthesis` on
P4. An independent direct `f64` sum checks coefficients and overlap:
2,048 blocks, peak PCM error at most 1/131072, overlap error 4e-6.
Allocation reuse requires matching prior-block inputs and resets each frame.
`testdata/ac3/manifest.json` records fixtures. `f32-downmix` differs from
`f64` by at most two S16 levels across channel modes and LFE states.

DVD AC-3 substreams start with four private-stream bytes. Sources (accessed
2026-09-18) are Courtier-Dutton's
[DVD audio header](https://dvd.sourceforge.net/dvdinfo/lpcm.html) and
[US 6,278,838 B1](https://patents.google.com/patent/US6278838B1/en), Figure 2.
Pointer origin `payload_offset = 3 + pointer` is an inference checked with
generated mux output. First complete frames need PTS; later PTS matches
1,536-sample steps within one 90 kHz tick across 33-bit wrap. PTS requires
a frame start. Selected chapter cuts permit incomplete tails. DVD tracks
need 48 kHz, at most six channels. Downmix follows ETSI V1.4.1 4.4.2.4,
4.4.2.5, 4.4.2.8, 6.6, 6.8.1: Lo/Ro weights, fixed headroom, dialogue
gain, rounded S16LE; LFE and compression are excluded from downmix.

Six-channel order is FL, FR, FC, LFE, SL, SR. Output requires the source
PCM rate, a compatible device format, and a known speaker map; stereo is
the fallback. macOS reads CoreAudio's preferred layout through SDK 15.5
`kAudioDevicePropertyPreferredChannelLayout` and
`kAudioFormatProperty_ChannelLayoutForTag/Bitmap`. Linux reads the default
PipeWire sink's `audio.position` through `wpctl` when ALSA default PCM uses
PipeWire. The sink must have exactly six known speakers.

`--speaker-map FL,FR,FC,LFE,SL,SR` supplies a known device order;
`--stereo` selects downmix. An audio service can expose six mixing channels
on a physical stereo device, so the user must know the speaker order.
CPAL 0.18.2 reports count, format, and rate
([API](https://docs.rs/cpal/0.18.2/cpal/struct.SupportedStreamConfig.html),
accessed 2026-09-18). WirePlumber documents
`wpctl inspect @DEFAULT_AUDIO_SINK@` and `audio.position`
([wpctl](https://pipewire.pages.freedesktop.org/wireplumber/man/wpctl.html),
[ALSA device properties](https://pipewire.pages.freedesktop.org/wireplumber/daemon/configuration/alsa.html),
accessed 2026-10-05).

```sh
cargo run --release -p dvd-p4-host --bin decode-ac3 -- input.ac3 output.f32
python3 tools/ac3/generate-fixtures.py
python3 tools/ac3/manual-fixture.py
cargo test -p dvd-p4-ac3 --locked
```

`decode-ac3` writes native-order `f32le` from elementary frames to a new path.

## MPEG-1 Layer II

`dvd-p4-mp2` emits interleaved `f32`, 1,152 samples per channel: mono,
stereo, joint stereo, or dual channel at 32/44.1/48 kHz. Decode validates
the four-byte header and borrowed frame; syntax/CRC failure keeps output
and history. Frames are at most 1,729 bytes; output holds 1,152 mono or
2,304 stereo values. State and workspace each use under 9 KiB.
Seek, discontinuity, rate, or channel-count changes reset history;
bitrate and stereo-mode changes keep it.

ISO/IEC 11172-3:1993, first edition (1993-08-01): 2.4.1.3,
2.4.2.3, 2.4.1.6, 2.4.2.6, 2.4.3.1, 2.4.3.3.1–2.4.3.3.5,
Figure A.2, A.9, Tables B.1, B.2a–B.2d, B.3–B.5. The
[public ISO mirror](https://previewnorm.com/iec/ISO%20IEC%2011172-3-1993%20PDF.pdf)
has OCR errors. Constants were checked against
[ETSI TS 103 466 V1.1.1 (2016-10)](https://www.etsi.org/deliver/etsi_ts/103400_103499/103466/01.01.01_60/ts_103466v010101p.pdf),
5.2.3, 5.2.7 Tables 4–5, 5.2.8, 5.3.1, 5.4.1, B.2, C.1.
MP2 uses ISO framing and CRC. Window `D[i] = round(C[i]*2^21)/2^16` agrees
with readable ISO Table B.3 values.

The parser rejects free format, other versions/layers, forbidden bitrate/
mode pairs, emphasis, invalid quantizers, bad CRC, and truncation. CRC covers
header suffix, allocation, scale-factor selection; ancillary bits are
ignored. PCM clips to [-1,1]; history keeps full range. DVD `play` uses IFO
MPEG-1 mode 2 for 48 kHz mono/stereo; PGC physical stream selects PES ID
`0xc0..=0xc7`. Host and P4 join PES fragments, keep first-frame PTS, emit 48 kHz
stereo S16LE. Mono duplicates left/right; local six-channel output uses
front left/right. Missing frames, format/PTS mismatch, or incomplete final
frames fail; host chapter cuts permit partial tails. Mode 3 is rejected.

P4 enables `fast-synthesis`: 32 matrix rows produce all 64 through cosine
symmetry (ISO/IEC 11172-3:1993, 2.4.3.3.5, Figure A.2). Tests compare finite
subband inputs against the 64-row scalar reference and check fixture PCM.
`ring-history` indexes 16 history blocks instead of copying 960 values
per slot. Tests compare PCM and logical history with the shift kernel across
ring wraps. `playback-profile` logs MP2 stage times every 30 video frames.

DVD IFO uses the [DVD-Book exception](PROVENANCE.md) and Book edition
listed under LPCM. Coding mode 2 comes from Courtier-Dutton,
[IFO headers](https://dvd.sourceforge.net/dvdinfo/ifo.html)
(accessed 2026-10-04). MPEG audio PES IDs and PTS rules use ITU-T H.222.0
(10/2014), 2.4.3.6–2.4.3.7 and 2.5.3.1–2.5.3.7. The physical stream mapping
is a project inference. Generated tests check parser and playback.
`testdata/mp2/manifest.json` records fixture commands and digests; manual
streams cover 17 quantizer classes and four scale-factor modes. Oracle
regression limits RMS to 2e-6 and peak to 2e-5. Physical results are in
[testing](TESTING.md).

```sh
cargo run --release -p dvd-p4-host --bin decode-mp2 -- input.mp2 output.f32
python3 tools/mp2/generate-fixtures.py
cargo test -p dvd-p4-mp2 --locked
```

`decode-mp2` writes mono or left/right `f32le` from elementary frames to a
new path.
