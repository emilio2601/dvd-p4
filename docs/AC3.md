# AC-3

`dvd-p4-ac3` is an allocation-free `no_std` AC-3 decoder. It has no runtime
dependencies and forbids unsafe code. It returns native-channel, interleaved
`f32` PCM. Each frame produces 1536 samples per channel.

## Sources

The frame prefix uses [ETSI TS 102 366 V1.3.1 (2014-08)](https://www.etsi.org/deliver/etsi_ts/102300_102399/102366/01.03.01_60/ts_102366v010301p.pdf),
clauses 4.3.1, 4.3.2, 4.4.1.1 to 4.4.1.4, and 4.4.2.1 to 4.4.2.2.

The decoder uses [ETSI TS 102 366 V1.4.1 (2017-09)](https://www.etsi.org/deliver/etsi_ts/102300_102399/102366/01.04.01_60/ts_102366v010401p.pdf):

| Part | Clauses |
| --- | --- |
| Bit stream information and audio blocks | 4.3.2, 4.3.3, 4.4.2, 4.4.3 |
| Exponents | 6.1.2, 6.1.3 |
| Bit allocation and delta allocation | 6.2.2.1 to 6.2.2.7, 6.2.3 |
| Mantissas and dither | 6.3.2 to 6.3.5 |
| Coupling and phase | 6.4.2, 6.4.3, 4.4.3.9 |
| Stereo rematrixing | 6.5.2, 6.5.3 |
| Long and short inverse transforms | 6.9.4.1, 6.9.4.2 |
| CRC and consistency checks | 6.10.1, 6.10.2 |
| Alternate BSI field lengths | Annex D.1.2 |

No codec implementation source was used. Standards remain outside the repository.

## API and limits

`FrameHeader::parse` reads six bytes. `Frame::parse` returns one borrowed
frame and the remaining input. These functions do not validate the audio body.
`Decoder::decode_frame` checks both CRC regions and decodes all six audio blocks.
It returns the number of input bytes consumed and PCM values written.

Input starts at a syncword, in normal byte order. The caller removes PES
headers, retains partial input, and finds synchronization. A frame is at most
3840 bytes. Versions 0 through 8 and rates 32, 44.1, and 48 kHz are accepted.
Enhanced AC-3 and reduced-rate extensions are rejected.

The decoder supports grouped mantissas, all exponent strategies, coupling,
phase flags, rematrixing, delta bit allocation, block switching, and LFE.
Optional BSI and dynamic-range fields are read to retain bit alignment.
Dialogue normalization, compression, and downmix are not applied. This is a
raw PCM API, not a complete playback gain policy.

The output range is -1 to +1. The output order is:

| `acmod` | Full-bandwidth channels |
| --- | --- |
| 0 | Ch1, Ch2 (dual mono) |
| 1 | C |
| 2 | L, R |
| 3 | L, C, R |
| 4 | L, R, S |
| 5 | L, C, R, S |
| 6 | L, R, Ls, Rs |
| 7 | L, C, R, Ls, Rs |

LFE is last when present. This order differs from WAV order for some layouts.

The caller owns `Decoder`, `Workspace`, and the output slice. Workspace is
less than 80 KiB; persistent state is less than 13 KiB. Output needs at most
9216 `f32` values. Platform code selects heap, stack, or static storage.
No I/O, clocks, threads, logging, or allocation occurs in the codec.

On error, output and persistent state are unchanged. Scratch contents are
unspecified. Call `Decoder::reset` after a seek or discontinuity. A rate or
layout change requires a reset. The first frame starts with zero overlap.

CRC validation covers the complete frame before decoding. The decoder does
not enforce the clause 4.5 encoder requirement that blocks 0 and 1 fit in the
first 5/8 region. The generated `mono48` and `stereo44` streams exceed that
boundary. They have valid CRCs and decode to the recorded oracle PCM. This
choice does not permit a syntax read outside the complete frame.

## Scalar kernels and numeric constants

`allocation.rs`, `mantissa.rs`, and `synthesis.rs` are separate scalar stages.
The inverse transform uses a direct complex sum. It is a reference kernel;
no real-time performance claim is made for ESP32-P4.

`build.rs` calculates trigonometric values and a Kaiser-Bessel-derived window
with alpha 5. The window agrees with Table 6.33 at its printed precision.
It calculates the log-addition values with a scale of 128 units per 6 dB.
Integer truncation agrees with all 256 entries of Table 6.14. A base-2
approximation does not give the same integers. Band boundaries, quantizers,
and most bit allocation constants are calculated from compact rules. Hearing
thresholds retain the required small set of numeric constants from Table 6.15.

Dither uses an independent, deterministic uniform generator, as permitted by
6.3.4. It will not match another decoder's random samples. Floating-point
rounding can also differ across targets.

## Host command

From the repository root:

```sh
cargo run --release -p dvd-p4-host --bin decode-ac3 -- input.ac3 output.f32
```

The output is native-channel interleaved `f32le`. The command prints the rate,
layout, and frame count. It creates a new output file and rejects an existing
path. On a later input error, the file contains only preceding complete frames.
DVD PES assembly, player routing, timestamps, gain, and device output are not
part of this command.

## Test evidence

`testdata/ac3/manifest.json` records synthetic PCM generation, FFmpeg 8.1.1
commands, source/input/reference digests, and outcomes. The encoder and decoder
are binary-only oracles. The reference PCM comes only from project-owned
synthetic signals. No commercial media or its decoded output is included.

`switching-manifest.json` and `coupled-manifest.json` record independent manual
streams. Their writer imports no production code or tables. These streams
exercise long/short transforms, transitions across frames, coefficient order,
coupling coordinates, phase inversion, and stereo rematrixing without dither.
Their maximum sample errors against the oracle are below 2e-8. Tool-generated
streams test all three sample rates, mono, stereo, 5.1, LFE, and silence.
Noise-rich streams use per-channel error bounds because dither is independent.

Tests also cover truncation, reserved codes, CRC failures, invalid reuse,
exponent range, quantizer groups, format changes, reset, and transactional
failure in a later block. CRC-valid mutations reach syntax checks.

Regenerate the fixtures from the root:

```sh
python3 tools/ac3/generate-fixtures.py
python3 tools/ac3/manual-fixture.py
cargo test -p dvd-p4-ac3 --locked
```

Run the host-only fuzz target from `fuzz/`:

```sh
mkdir -p corpus/ac3_decoder
cp ../testdata/ac3/*.ac3 corpus/ac3_decoder/
cargo fuzz run ac3_decoder corpus/ac3_decoder -- -max_len=8192 -max_total_time=30 -timeout=10
```

The harness tries original input, then repairs CRC words with independent
polynomial division to test syntax and DSP paths. A local sanitizer run
completed 25028 executions in 31 seconds without a failure. This is a smoke
test, not proof of full conformance.

## DVD playback

The host `play-dvd` and `decode-dvd` commands accept `--audio N` (default 1).
The selected IFO track can use 48 kHz AC-3 with up to six channels and up to
448 kbit/s. The host assembles private-stream frames and applies dialogue
normalization and either a Lo/Ro stereo downmix or native 5.1 speaker routing. See `docs/DVD_FORMATS.md` for packet,
clock, chapter-cut, and gain policies. The native decoder reports mix metadata;
it does not apply playback gains to its native-channel output.

## Remaining work

Expand independent conformance coverage for rare metadata and delta
allocation combinations. Optimize the scalar inverse transform, then validate
SIMD or DSP kernels against it. Measure time and memory on ESP32-P4.


## Host surround output

Local `play-dvd` output can use 48 kHz six-channel PCM. The internal order is
FL, FR, FC, LFE, SL, SR. AC-3 native order comes from ETSI TS 102 366 V1.4.1,
Table 4.3. The host reorders these samples, applies dialogue gain from 6.6,
and rounds to S16LE. It does not apply downmix headroom, bass management,
compression, or extra LFE gain. A single surround channel is sent to both
surround speakers at -3 dB. Mono uses FC. Stereo and dual mono use FL/FR;
dual mono retains independent dialogue gains. Absent channels are zero.
LPCM stereo uses FL/FR. Only one source decoder is active.

CPAL 0.18.2 `SupportedStreamConfig` reports channel count, sample format, and
rate, but no speaker positions. API documentation, accessed 2026-09-18:
<https://docs.rs/cpal/0.18.2/cpal/struct.SupportedStreamConfig.html>.
The sink accepts exactly six channels at 48 kHz only after it has a speaker
map. Eight-channel devices without a six-channel format use stereo fallback.
The map is applied at the callback queue boundary. Counts, queue capacity,
seek trims, and clocks use sample frames, not interleaved sample counts.

On macOS, the map uses the selected CPAL device ID as a CoreAudio UID. A UID
that cannot be resolved disables automatic surround. The host reads that
device's output `kAudioDevicePropertyPreferredChannelLayout`. Standard tags
and bitmaps are expanded by `AudioFormatGetProperty`. It accepts exactly one
each of left, right, center, LFE, left surround, and right surround. Side,
direct, and rear surround labels map to SL/SR. Unknown or duplicate positions
use stereo. It does not infer positions from the channel count.

Apple API provenance: installed macOS SDK 15.5 declarations and documentation:
`CoreAudio/AudioHardware.h`, `kAudioHardwarePropertyTranslateUIDToDevice`;
`CoreAudio/AudioHardwareBase.h`, `kAudioDevicePropertyPreferredChannelLayout`;
`CoreAudioTypes/CoreAudioBaseTypes.h`, `AudioChannelLayout`,
`AudioChannelDescription`, and channel-label constants;
`AudioToolbox/AudioFormat.h`, `kAudioFormatProperty_ChannelLayoutForTag` and
`kAudioFormatProperty_ChannelLayoutForBitmap`; `CoreFoundation/CFString.h`,
UTF-8 string creation. The FFI is isolated in `audio/macos_layout.rs`.
These are platform API declarations, not codec or player source.

Other platforms require `--speaker-map` for six-channel output. Supply all
six labels in the order used by the configured device. Example:

```sh
cargo run --release -p dvd-p4-host -- play-dvd disc.iso --audio 2 \
  --speaker-map FL,FR,FC,LFE,SL,SR
```

`--stereo` forces downmix. These options are exclusive and apply to `play-dvd`
only. If a six-channel stream cannot be opened, the host reports the reason
and attempts stereo. The negotiated output remains fixed across track and
chapter changes. The track notice shows source and output channel counts.
The device must be configured and calibrated by the OS or audio interface.
This is decoded PCM output. AC-3 bitstream passthrough is not implemented.
The P4 companion wire protocol remains 48 kHz stereo S16LE.
