# Audio formats

The portable `dvd-lpcm`, `ac3`, `mp2`, and `dts` crates compile without
`std`. Platforms own I/O, allocation, clocks, and playback gain. The companion
output is 48 kHz stereo S16LE. Local playback can also use mapped six-channel
AC-3 or DTS Core. No DVD, player, or codec implementation source was used.

## DTS Core implementation status

`dvd-p4-dts` reads 16-bit big-endian DTS Core frames. It reads the DVD
DTS packet header and joins frames across PES payloads. It keeps the PTS of
each first frame start. IFO selection maps DTS coding mode 6 to substreams
`0x88..=0x8f`. The scalar decoder unpacks direct, block, and Huffman sample
indexes and scale factors. It reconstructs ADPCM prediction, high-frequency
VQ, joint subbands, and sum/difference bands. It uses the 32-band synthesis
filter and interpolates LFE samples. The host path emits 48 kHz S16LE PCM
for Core arrangements 0 through 15 with a matching IFO channel count. It
removes the deficit samples from a termination frame. It checks coded and
valid sample counts. The P4 path reports that the DTS PCM decoder is not
available.

The host rejects 14-bit packing and extensions. A frame with another sample
rate is also rejected. The IFO channel count has a limit of eight. Thus a
Core mode with eight primary channels and LFE cannot match an IFO count.
The three-bit IFO field can carry a count of seven or eight. Permission for
those DTS arrangements in DVD-Video is not verified from the DVD-Video Book.
Table 5-4 names the speakers. The host maps them to a six-channel output bus.
Its output matrix splits a speaker between two bus positions at -3 dB per
position. This output matrix is a project choice; Table 5-4 does not give
downmix coefficients. Dynamic range metadata is read but is not applied.
The host uses the dialogue gain
field. It applies a primary-channel output gain and clips to signed 16-bit
PCM. The LFE scale to PCM units is an inference from the sample format. The
checked-in oracle tool compares these paths with executable output.
The two DTS VQ tables are staged in `crates/dts/src/vq_tables.rs` under
the exception in `docs/PROVENANCE.md`. The decoder uses both tables.
The frame length is at most 16,384 bytes. A normal frame has 256 to 4,096
samples per channel. A termination frame can have fewer valid samples. A
complete frame can cross DVD PES packet boundaries.

The format source is [ETSI TS 102 114 V1.4.1 (2012-09)](https://www.etsi.org/deliver/etsi_ts/102100_102199/102114/01.04.01_60/ts_102114v010401p.pdf),
5.2–5.5, Tables 5-1 through 5-7, 5-21, 5-24, 5-26, 5-28, 5-29, and Annexes
C.2.1–C.2.6, D.1, D.2, D.3, D.5, D.8, and D.10.1–D.10.2. Four codewords missing from Table D65 and
one repeated symbol in Table D129 are resolved with
[ETSI TS 102 114 V1.2.1 (2002-12)](https://multimedia.cx/mirror/dts2.pdf),
D.5.11–D.5.12. The test streams and VOB come from
`tools/dts/generate-fixtures.sh` and
`tools/dts/generate-feature-frames.py`. Their tool versions and commands are
in `testdata/dts/manifest.json` and `testdata/dts/feature-manifest.json`.
Run `sh tools/dts/compare-pcm.sh` to reproduce stereo, center, LFE, ADPCM,
VQ, Huffman scale, joint, and sum/difference waveform comparisons with the
FFmpeg executable. Generated channel frames test every Core arrangement and
each primary-channel route to stereo and six-channel PCM. The generated
termination frames test sample count and output timing.
The FFmpeg executable does not decode a termination deficit.
Run `python3 tools/dts/generate-dvd.py` to author a two-second local test ISO.
The tool writes `work/dts-dvd/dts.iso` and a command manifest. Run
`target/release/dvd-p4-host decode-dvd work/dts-dvd/dts.iso` to check the
complete host decode path. Local playback uses
`target/release/dvd-p4-host play iso:work/dts-dvd/dts.iso`.

DVD Specifications for Read-Only Disc, Part 3: Video Specifications, Version
1.14 is unavailable. Public substitute syntax sources are Courtier-Dutton,
[IFO file, Audio Attributes](https://dvd.sourceforge.net/dvdinfo/ifo.html)
(accessed 2026-09-29); [US 6,278,838 B1](https://patents.google.com/patent/US6278838B1/en),
Figure 2 and its private-stream ID table (accessed 2026-09-29); and
[EP 1 278 195 A2](https://patents.google.com/patent/EP1278195A2/en),
Table 21 and Notes 1–3 (accessed 2026-09-29). They identify DTS substreams
`0x88..=0x8f`; the EP patent gives the DTS frame count and pointer fields.
The IFO coding mode comes from Courtier-Dutton, “Audio Attributes,” and
[EP 1 280 157 A2](https://patents.google.com/patent/EP1280157A2/en),
Table 1 and Figure 8A (accessed 2026-09-29).
The generated VOB confirms that a nonzero pointer gives a frame start at
payload offset `3 + pointer`. A packet with no frame start can point to the
end of its payload. The zero-pointer form is also accepted. Other pointer
forms are rejected. The generated VOB is a host playback test fixture. It
does not establish support for all DVD DTS streams.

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
bounds instead of rejecting them. Fixture identities and commands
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
trim or flush tail is added. No DVD PES routing or DVD `play` integration is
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
