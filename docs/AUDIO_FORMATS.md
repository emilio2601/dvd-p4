# Audio formats

The portable `dvd-lpcm`, `ac3`, `mp2`, and `dts` crates use `no_std`.
Platforms own I/O, allocation, clocks, and gain. The P4 link sends 48 kHz
stereo S16LE. Local playback can also map AC-3 or DTS Core to six channels.

## DTS Core

`dvd-p4-dts` accepts 16-bit big-endian, 48 kHz DTS Core frames of at most
16,384 bytes. Frames hold 256–4,096 samples per channel; termination frames
may declare fewer. The packet reader joins PES fragments and keeps the PTS
of each first frame. IFO mode 6 maps to substreams `0x88..=0x8f`. The
scalar decoder handles direct, block, and Huffman codes; ADPCM, VQ, joint
and sum/difference subbands; 32-band synthesis; and LFE. The host emits
S16LE for arrangements 0–15 with matching IFO channel count and removes
termination deficit samples. P4 uses `f32` stereo; the host defaults to
`f64`. `f32-synthesis` selects `f32` in the crate. P4 codec storage uses
PSRAM; PCM takes link priority over video.

IFO selection accepts one to eight speakers (ETSI Table 5-4). The six-channel
bus splits a speaker across two positions at −3 dB each. Dialogue and
primary gains precede S16 clipping. LFE scale is inferred from the sample
format. The VQ tables in `crates/dts/src/vq_tables.rs` follow the
[provenance exception](PROVENANCE.md).

The format source is [ETSI TS 102 114 V1.4.1 (2012-09)](https://www.etsi.org/deliver/etsi_ts/102100_102199/102114/01.04.01_60/ts_102114v010401p.pdf),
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
Table 1, Figure 8A. These give IFO coding, substream IDs, frame count, and
pointer fields. A generated VOB confirms a nonzero frame pointer begins at
payload offset `3 + pointer`. A continuation may point to payload end; the
parser also accepts pointer zero.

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
channel. `FrameHeader::parse` reads six bytes; `Frame::parse` borrows a
frame; `decode_frame` checks both CRC regions and six blocks before commit.
Frames are at most 3,840 bytes. It accepts 32, 44.1, and 48 kHz and
bit-stream versions 0–8. Enhanced AC-3 and reduced-rate extensions are
rejected. The caller joins PES fragments and resets on seek,
discontinuity, rate, or layout change. Each new frame starts with zero
overlap.

Header syntax follows [ETSI TS 102 366 V1.3.1 (2014-08)](https://www.etsi.org/deliver/etsi_ts/102300_102399/102366/01.03.01_60/ts_102366v010301p.pdf),
4.3.1–4.3.2, 4.4.1.1–4.4.1.4, 4.4.2.1–4.4.2.2. Decode follows
[V1.4.1 (2017-09)](https://www.etsi.org/deliver/etsi_ts/102300_102399/102366/01.04.01_60/ts_102366v010401p.pdf):
4.3.2–4.3.3, 4.4.2–4.4.3, 6.1.2–6.1.3, 6.2.2.1–6.2.2.7,
6.2.3, 6.3.2–6.3.5, 6.4.2–6.4.3, 4.4.3.9, 6.5.2–6.5.3,
6.9.4.1–6.9.4.2, 6.10.1–6.10.2, Annex D.1.2. These cover blocks,
exponents, allocation, mantissas, coupling, rematrix, transform, and CRC.

The decoder handles block switching, LFE, optional BSI, and dynamic range.
Native PCM clips to [-1,1]; the caller applies gain and downmix.
Full-bandwidth `acmod` order is 0 Ch1/Ch2; 1 C; 2 L/R; 3 L/C/R; 4 L/R/S;
5 L/C/R/S; 6 L/R/Ls/Rs; 7 L/C/R/Ls/Rs. LFE is last. Workspace is under
80 KiB, state under 13 KiB, and output at most 9,216 `f32` values.

The scalar reference uses a radix-2 inverse FFT. An independent direct sum
checks coefficients and overlap. Host decode uses `f64`; P4
`f32-synthesis` uses `f32`. In 2,048-block tests, peak PCM error is at most
1/131072 and overlap error 4e-6 against the direct `f64` sum. Allocation
reuse requires all inputs to match the prior block and resets each frame.
Fixtures are in `testdata/ac3/manifest.json`. `f32-downmix` differs by at
most two S16 levels from `f64` across channel modes and LFE states.

DVD AC-3 substreams start with four private-stream bytes. Sources (accessed
2026-09-18) are Courtier-Dutton's
[DVD audio header](https://dvd.sourceforge.net/dvdinfo/lpcm.html) and
[US 6,278,838 B1](https://patents.google.com/patent/US6278838B1/en), Figure 2.
Pointer origin `payload_offset = 3 + pointer` is a project inference checked
with generated mux output. The first complete frame needs PTS; later PTS
must match 1,536-sample steps within one 90 kHz tick across 33-bit wrap.
A packet with no frame start has no PTS. Only a selected chapter cut can
leave an incomplete tail. Playback downmix follows ETSI V1.4.1 4.4.2.4,
4.4.2.5, 4.4.2.8, 6.6, 6.8.1: Lo/Ro weights, fixed headroom, dialogue
gain, rounded S16LE, no LFE or compression. A DVD track needs 48 kHz and
at most six channels.

Local six-channel order is FL, FR, FC, LFE, SL, SR. Output requires
48 kHz, a compatible device format, and a known speaker map; stereo is
the fallback. P4 sends stereo PCM. macOS reads CoreAudio's preferred layout through SDK 15.5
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

`decode-ac3` reads elementary frames and writes native-order `f32le` to a
new path.

## MPEG-1 Layer II

`dvd-p4-mp2` emits interleaved `f32`, 1,152 samples per channel. It accepts
mono, stereo, joint stereo, and dual channel at 32, 44.1, or 48 kHz. The
four-byte header and borrowed frame are validated before decode; syntax or
CRC failure keeps output and history. Frames are at most 1,729 bytes;
output needs 1,152 mono or 2,304 stereo values. State and workspace each
use under 9 KiB. Seek, discontinuity, rate, or channel-count changes reset
history; bitrate and stereo-mode changes keep it.

Source: ISO/IEC 11172-3:1993, first edition (1993-08-01), 2.4.1.3,
2.4.2.3, 2.4.1.6, 2.4.2.6, 2.4.3.1, 2.4.3.3.1–2.4.3.3.5,
Figure A.2, A.9, Tables B.1, B.2a–B.2d, B.3–B.5. The
[public ISO mirror](https://previewnorm.com/iec/ISO%20IEC%2011172-3-1993%20PDF.pdf)
has OCR errors. Constants were checked against
[ETSI TS 103 466 V1.1.1 (2016-10)](https://www.etsi.org/deliver/etsi_ts/103400_103499/103466/01.01.01_60/ts_103466v010101p.pdf),
5.2.3, 5.2.7 Tables 4–5, 5.2.8, 5.3.1, 5.4.1, B.2, C.1. DAB framing and
extra CRC are unused. Window `D[i] = round(C[i]*2^21)/2^16` agrees with
readable ISO Table B.3 values.

The subset rejects free format, other versions/layers, forbidden bitrate and
mode pairs, emphasis, invalid quantizers, bad CRC, and truncation. CRC covers
header suffix, allocation, and scale-factor selection. Ancillary bits are
ignored. PCM clips to [-1,1]; synthesis history retains its full range.
DVD `play` selects IFO MPEG-1 coding mode 2 for 48 kHz mono or stereo. PGC
physical stream selects MPEG audio PES ID `0xc0..=0xc7`. Host and P4 join
PES fragments, use each first-frame PTS, and send 48 kHz stereo S16LE. Mono
duplicates to both channels; local six-channel output uses front left/right.
Missing selected frames, format or timestamp mismatch, and incomplete final
frames fail. A host chapter cut may discard its partial final frame. MPEG-2
audio mode 3 is outside the subset.

The unavailable DVD Specifications for Read-Only Disc, Part 3: Video
Specifications, Version 1.14 follow the [DVD-Book exception](PROVENANCE.md).
IFO coding mode 2 comes from Courtier-Dutton,
[IFO headers](https://dvd.sourceforge.net/dvdinfo/ifo.html)
(accessed 2026-10-04). MPEG audio PES IDs and PTS rules use ITU-T H.222.0
(10/2014), 2.4.3.6–2.4.3.7 and 2.5.3.1–2.5.3.7. The physical stream mapping
is a project inference. Generated tests check parser and playback; a physical
MP2 DVD check is pending. Fixture commands and digests are in
`testdata/mp2/manifest.json`; manual streams cover 17 quantizer classes and
four scale-factor modes. Oracle regression limits RMS to 2e-6 and peak to
2e-5.

```sh
cargo run --release -p dvd-p4-host --bin decode-mp2 -- input.mp2 output.f32
python3 tools/mp2/generate-fixtures.py
cargo test -p dvd-p4-mp2 --locked
```

`decode-mp2` reads elementary frames and writes mono or left/right `f32le`
to a new path.
