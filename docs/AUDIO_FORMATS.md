# Audio formats

Host and P4 playback accept the same DVD audio tracks. With `--p4`, the
board decodes the track and sends PCM over USB to the host audio device.

| DVD track | Accepted input | Decoded PCM on host and P4 |
| --- | --- | --- |
| AC-3 | 48 kHz, 1–6 channels | 48 kHz S16LE, stereo or 5.1 |
| DTS Core | 48 kHz, 16-bit big-endian packing, 1–8 channels | 48 kHz S16LE, stereo or 5.1 |
| DVD LPCM | 48 or 96 kHz, 16/20/24 bits, 1–8 channels, up to 6.144 Mbit/s | Source rate, stereo or 5.1. S16LE for 16-bit input, S24LE for 20/24-bit input |
| MPEG-1 Layer II (MP2) | 48 kHz, mono or stereo | 48 kHz S16LE, front left and right. Mono feeds both channels |

## Stereo and surround output

A six-channel track plays in 5.1 when the host opens a six-channel device
at the source rate with a compatible PCM format and a known speaker map.
Stereo is the fallback. Host playback keeps the open device layout when
tracks change at the same rate and PCM width. The P4 selects from the
formats the host advertises.
The [wire protocol](COMPANION.md#wire-protocol) allows 44.1/48/96 kHz and
1–8 channels. The host preserves S24 precision with 32-bit integer or float output.

On Linux with ALSA default PCM routed through PipeWire, check `audio.position`
with `wpctl inspect @DEFAULT_AUDIO_SINK@`. On macOS the player reads the
CoreAudio layout. To supply the map yourself, pass
`--speaker-map FL,FR,FC,LFE,SL,SR` with the labels in device order. A mixer
can expose six channels for physical stereo speakers. Use `--stereo` to
request a downmix. See [playback options](CLI.md#playback).

CPAL 0.18.2 supplies channel count, rate, and sample format via
[SupportedStreamConfig](https://docs.rs/cpal/0.18.2/cpal/struct.SupportedStreamConfig.html)
(accessed 2026-09-18). CoreAudio uses SDK 15.5
`kAudioDevicePropertyPreferredChannelLayout` and
`kAudioFormatProperty_ChannelLayoutForTag/Bitmap`. For PipeWire see
[wpctl](https://pipewire.pages.freedesktop.org/wireplumber/man/wpctl.html)
and [ALSA device properties](https://pipewire.pages.freedesktop.org/wireplumber/daemon/configuration/alsa.html)
(accessed 2026-10-05).

## DTS Core

IFO coding mode 6 selects a DTS substream in `0x88..=0x8f`. The packet
reader joins PES fragments and keeps the first frame's PTS. A core frame
holds up to 16,384 bytes and 256–4,096 coded samples per channel. The
decoder checks arrangements 0–15 against the IFO channel count, rejects
extensions, and removes the final deficit samples from termination frames.
It supports direct, block, and Huffman codes, ADPCM, VQ, joint and
sum/difference subbands, 32-band `f32` synthesis, and LFE.

When one source speaker maps to two output positions, the six-channel mix
applies −3 dB to each. Dialogue and primary gains precede S16 clipping.
The source sample format determines the inferred LFE scale.
`crates/dts/src/vq_tables.rs` follows the [DTS codebook exception](PROVENANCE.md#dts-codebook-exception).

Coding follows [ETSI TS 102 114 V1.4.1 (2012-09)](https://www.etsi.org/deliver/etsi_ts/102100_102199/102114/01.04.01_60/ts_102114v010401p.pdf),
5.2–5.5, Tables 5-1–5-7, 5-21, 5-24, 5-26, 5-28–5-29, Annexes
C.2.1–C.2.6 and D.1–D.3, D.5, D.8, D.10.1–D.10.2. Four D65 codewords
and D129 symbol +37 use [V1.2.1 (2002-12)](https://multimedia.cx/mirror/dts2.pdf),
D.5.11–D.5.12.

DVD packet syntax uses the following sources (accessed 2026-09-29).

- Courtier-Dutton, [IFO Audio Attributes](https://dvd.sourceforge.net/dvdinfo/ifo.html)
- [US 6,278,838 B1](https://patents.google.com/patent/US6278838B1/en), Figure 2
- [EP 1 278 195 A2](https://patents.google.com/patent/EP1278195A2/en), Table 21, Notes 1–3
- [EP 1 280 157 A2](https://patents.google.com/patent/EP1280157A2/en), Table 1, Figure 8A

Generated VOBs confirm nonzero pointer origin `3 + pointer`. Continuations
may point to payload end or use pointer zero.

The [DTS fixtures](../testdata/dts/manifest.json) use `tools/dts/generate-fixtures.sh`.
[Feature frames](../testdata/dts/feature-manifest.json) use `tools/dts/generate-feature-frames.py`.
Run `python3 tools/dts/pcm-oracle.py` for sampled PCM (FFmpeg 9.0.2) or
`sh tools/dts/compare-pcm.sh` for full waveforms.

```sh
python3 tools/dts/generate-dvd.py
target/release/dvd-p4-host decode-dvd work/dts-dvd/dts.iso
target/release/dvd-p4-host play work/dts-dvd/dts.iso
```

## DVD LPCM

`dvd-p4-dvd-lpcm` reads `private_stream_1` PES payloads with substream
IDs `0xa0..=0xa7` and optional 33-bit, 90 kHz PTS. Each DVD audio frame
spans 150 PTS ticks (80 samples at 48 kHz or 160 at 96 kHz). Interleaved
20-bit samples occupy 24 bits with four zero low bits. Stereo downmix
sends center and LFE to both sides and each surround channel to its own
side with fixed-point weights.

| Payload byte | Field |
| ---: | --- |
| 0 | substream ID: high five bits `10100`, low three select 0–7 |
| 1 | count of audio frames starting in this payload |
| 2–3 | big-endian `first_access_unit_pointer` |
| 4 | emphasis, mute, reserved zero, five-bit frame number |
| 5 | two-bit width, two-bit rate, reserved zero, channels minus one |
| 6 | dynamic-range value |
| 7 onward | packed channel samples |

A 20/24-bit group packs two sample times, high 16-bit words first,
then low nibbles or bytes (US 6,112,170, Figures 1C–1D). The decoder keeps
partial groups between PES packets.

For nonzero count, `first_audio_frame_offset = 3 + pointer` and
`continuation_bytes = pointer - 4`. The decoder skips to the first frame
start on entry, then keeps all audio. The next boundary is frame byte length
minus retained byte phase, or offset zero at zero phase. A pointer/count
conflict records the derived boundary. The player requires a zero pointer
when the packet contains no frame starts.

The first PTS anchors the pointed or first completed sample.
`time_720khz(sample) = unwrapped_pts_90khz*8 + floor((sample-anchor_sample)*720000/sample_rate)`.
At 96 kHz the clock rounds half-ticks down. Each PTS must resolve within
its packet and advance by less than `2^32` ticks modulo `2^33`.
`push_packet` validates the header, PTS, arithmetic, and output capacity
before writing. It buffers up to 47 bytes. `finish` rejects a partial group.

The [DVD-Book exception](PROVENANCE.md#dvd-book-exception) covers *DVD
Specifications for Read-Only Disc, Part 3: Video Specifications*, v1.14.
LPCM syntax uses these substitutes (accessed 2026-09-07).

- Courtier-Dutton, [Audio pack for LPCM](https://dvd.sourceforge.net/dvdinfo/lpcm.html)
- [US 2008/0225658 A1](https://patents.google.com/patent/US20080225658A1/en), [0006]–[0011], [0043], [0056]–[0071], [0090]–[0091], Figure 2
- [EP 0 855 715 A2](https://patents.google.com/patent/EP0855715A2/en), Figures 5a, 8a–8c, Tables 11–12
- [US 6,112,170](https://patents.justia.com/patent/6112170), Figures 1A–1D
- [US 5,838,874](https://patents.google.com/patent/US5838874A/en), Figure 51B
- [DVD-Audio Tools](https://dvd-audio.sourceforge.io/spec/aob.shtml), “MPEG Syntax” and “LPCM Header”

PES timestamps follow ITU-T H.222.0 (10/2014), 2.4.3.6–2.4.3.7 and 2.7.5.

## AC-3

`dvd-p4-ac3` accepts 32/44.1/48 kHz elementary frames, bitstream versions
0–8, up to 3,840 bytes. It rejects Enhanced AC-3 and reduced-rate extensions.
`FrameHeader::parse` reads six bytes. `Frame::parse` borrows the frame.
`decode_frame` checks both CRC regions and all six blocks before emitting
1,536 interleaved `f32` samples per channel. Successive frames share
transform overlap. A reset clears overlap, dither, and format.

Header syntax follows [ETSI TS 102 366 V1.3.1 (2014-08)](https://www.etsi.org/deliver/etsi_ts/102300_102399/102366/01.03.01_60/ts_102366v010301p.pdf),
4.3.1–4.3.2, 4.4.1.1–4.4.1.4, 4.4.2.1–4.4.2.2. Decode follows
[V1.4.1 (2017-09)](https://www.etsi.org/deliver/etsi_ts/102300_102399/102366/01.04.01_60/ts_102366v010401p.pdf),
4.3.2–4.3.3, 4.4.2–4.4.3, 6.1.2–6.1.3, 6.2.2.1–6.2.2.7,
6.2.3, 6.3.2–6.3.5, 6.4.2–6.4.3, 4.4.3.9, 6.5.2–6.5.3,
6.9.4.1–6.9.4.2, 6.10.1–6.10.2, Annex D.1.2.

Decode handles block switching, LFE, optional BSI, and dynamic-range
metadata. PCM clips to [−1, 1]. The caller applies gain and downmix.
Native channel order follows `acmod` (0 Ch1/Ch2, 1 C, 2 L/R, 3 L/C/R,
4 L/R/S, 5 L/C/R/S, 6 L/R/Ls/Rs, 7 L/C/R/Ls/Rs). LFE comes last.
Workspace uses less than 80 KiB and state less than 13 KiB. Output holds
at most 9,216 `f32` values.

The scalar radix-2 inverse FFT uses `f32`. A direct `f64` sum checks
2,048 blocks with peak error limits of 1/131072 for PCM and 4e-6 for overlap.
Bit allocation reuse requires matching prior-block inputs and resets each
frame. Tests allow two S16 levels of difference between `f32` downmix and
the `f64` reference across channel modes and LFE states. See the
[AC-3 fixtures](../testdata/ac3/manifest.json).

DVD AC-3 substreams start with four private-stream bytes. Sources (accessed
2026-09-18) are Courtier-Dutton's
[DVD audio header](https://dvd.sourceforge.net/dvdinfo/lpcm.html) and
[US 6,278,838 B1](https://patents.google.com/patent/US6278838B1/en), Figure 2.
Pointer origin `payload_offset = 3 + pointer` is an inference checked with
generated mux output. The first frame needs a PTS. Later timestamps must
match 1,536-sample steps within one 90 kHz tick across 33-bit wrap. A timestamped
PES packet must include a frame start. At a declared DVD clock reset, the
player preserves decoder history and trims overlapping PCM if the overlap
is shorter than one frame (32 ms). Selected chapter cuts allow partial tails.

The stereo mix applies Lo/Ro weights, fixed headroom, and dialogue gain
before rounding to S16LE. It omits LFE and compression. See ETSI TS 102 366
V1.4.1, 4.4.2.4, 4.4.2.5, 4.4.2.8, 6.6, and 6.8.1.

```sh
cargo run --release -p dvd-p4-host --bin decode-ac3 -- input.ac3 output.f32
python3 tools/ac3/generate-fixtures.py
python3 tools/ac3/manual-fixture.py
cargo test -p dvd-p4-ac3 --locked
```

`decode-ac3` writes native-order `f32le` from elementary frames to a new path.

## MPEG-1 Layer II

The elementary-stream decoder accepts mono, stereo, joint stereo, and dual
channel at 32, 44.1, or 48 kHz. Frames are at most 1,729 bytes and yield
1,152 interleaved `f32` samples per channel. The decoder checks the four-byte
header and borrowed frame before committing output and history. State and
workspace each use under 9 KiB. Seeks, discontinuities, and rate or channel
count changes reset history. Bitrate and stereo-mode changes preserve it.

ISO/IEC 11172-3:1993, first edition (1993-08-01), clauses 2.4.1.3,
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
the header suffix, allocation, and scale-factor selection. The decoder ignores
ancillary bits and clips PCM to [−1, 1] while retaining full-range history.

DVD playback accepts IFO MPEG-1 coding mode 2 and rejects mode 3. The PGC
physical stream selects PES ID `0xc0..=0xc7`. Playback joins PES fragments
and keeps the first-frame PTS. Missing frames, format or PTS mismatches,
and incomplete final frames fail. Host chapter cuts allow partial tails.

Cosine symmetry gives all 64 synthesis rows from 32 (ISO/IEC 11172-3:1993,
2.4.3.3.5, Figure A.2). A 16-block ring saves copying 960 history values
per slot. Tests compare PCM and history across wraps with the full-row
reference and shift kernel. `playback-profile` logs MP2 stage times every
30 video frames.

DVD IFO uses the [DVD-Book exception](PROVENANCE.md) and Book edition
listed under LPCM. Coding mode 2 comes from Courtier-Dutton,
[IFO headers](https://dvd.sourceforge.net/dvdinfo/ifo.html)
(accessed 2026-10-04). MPEG audio PES IDs and PTS rules use ITU-T H.222.0
(10/2014), 2.4.3.6–2.4.3.7 and 2.5.3.1–2.5.3.7. Generated playback tests check
the inferred physical stream mapping. The [MP2 fixtures](../testdata/mp2/manifest.json)
cover 17 quantizer classes and four scale-factor modes, with PCM error
limits of 2e-6 RMS and 2e-5 peak. See [hardware checks](TESTING.md).

```sh
cargo run --release -p dvd-p4-host --bin decode-mp2 -- input.mp2 output.f32
python3 tools/mp2/generate-fixtures.py
cargo test -p dvd-p4-mp2 --locked
```

`decode-mp2` writes mono or left/right `f32le` from elementary frames to a
new path.
