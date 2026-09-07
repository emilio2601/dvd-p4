# DVD-Video LPCM parsing and unpacking

## Scope

`dvd-p4-dvd-lpcm` is a portable `no_std` layer between
`dvd-p4-mpeg-ps::Event::PrivateStream1` and the companion protocol's canonical
PCM representation. It consumes one complete `private_stream_1` PES payload
and its optional raw 33-bit 90 kHz PTS. It performs no allocation, I/O, clock,
thread, or logging work.

The initial decoder accepts one selected DVD LPCM substream (`0xa0..=0xa7`),
48 kHz, 16-bit, two-channel audio only. Output is signed 16-bit little-endian
PCM in interleaved left, right order. Host and ESP32-P4 playback integration is
outside this phase.

## Sources and clause mapping

The controlling but unavailable source is **DVD Specifications for Read-Only
Disc, Part 3: Video Specifications, Version 1.14**. Its private audio-stream
clauses are not available to this project, so the DVD-Book exception in
`PROVENANCE.md` applies. No DVD Book clause number is claimed.

Substitute sources, accessed 2026-09-07:

- James Courtier-Dutton, **DVD-Video Information, Audio pack for LPCM**, page
  section “Audio pack for LPCM”,
  <https://dvd.sourceforge.net/dvdinfo/lpcm.html>. This public unofficial field
  description supplies the substream-ID range, frame-header count, first-access
  pointer, audio-format bit fields, and three-byte audio-data-information
  layout. Its parent index explicitly characterizes the material as unofficial
  and partly reverse engineered.
- Seigo Suguta, Matsushita Electric Industrial Co., Ltd., **Audio data
  processing method and apparatus**, US 2008/0225658 A1, published 2008-09-18,
  paragraphs [0006]-[0011], [0043], [0056]-[0071], and [0090]-[0091],
  <https://patents.google.com/patent/US20080225658A1/en>. Figure 2 and the cited
  paragraphs independently describe the DVD-Video LPCM packet fields. Paragraph
  [0091] gives 80 samples as the 48 kHz audio-frame example and defines an audio
  frame's byte size as quantization width times sample count times channel
  count.
- Samsung Electronics Co., Ltd., **DVD audio disk reproducing device and
  method thereof**, EP 0 855 715 A2, published 1998-08-05, DVD-Video Figures
  5a and 8a-8c and Tables 11-12,
  <https://patents.google.com/patent/EP0855715A2/en>. Figure 5a and Table 11
  independently reproduce the LPCM packet/header shape and field encodings;
  Table 12 identifies the samples as simultaneous-channel two's-complement
  values. The later DVD-Audio embodiment in the same patent is not used.
- Keith F. Fife, LSI Logic Corporation, **Method for decompressing linear PCM
  and AC3 encoded audio gain value**, US 6,112,170, issued 2000-08-29,
  description of Figures 1A-1D,
  <https://patents.justia.com/patent/6112170>. The DVD LPCM background and Figure
  1B identify 16-bit samples as time-interleaved left, right, then any remaining
  channels.
- Sheau-Bao Ng et al., Toshiba Corporation and Time Warner Entertainment Co.,
  **Audiovisual encoding system with a reduced number of audio encoders**, US
  5,838,874, published 1998-11-17, Figure 51B and its description,
  <https://patents.google.com/patent/US5838874A/en>. The description defines the
  first-access pointer as a relative byte number from the pointer's last byte.
- **DVD-Audio Tools, DVD-Audio format documentation**, page “AOB file
  structure”, sections “MPEG Syntax” and “LPCM Header”,
  <https://dvd-audio.sourceforge.io/spec/aob.shtml>. This public unofficial
  description distinguishes VOB LPCM from AOB LPCM and corroborates a 150-tick
  VOB audio-frame duration and big-endian signed PCM storage. Only its explicit
  VOB comparisons and common PCM statements are used; AOB-specific headers are
  not applied to DVD-Video.
- **ITU-T Recommendation H.222.0 (10/2014)**, clauses 2.4.3.6, 2.4.3.7,
  and 2.7.5,
  <https://www.itu.int/rec/T-REC-H.222.0-201410-S/en>. These clauses govern the
  enclosing MPEG-2 PES packet, the 33-bit PTS, association of a PES PTS with
  the first access unit commencing in that PES, and the condition that an audio
  PES carrying PTS contain the first byte of an access unit. `dvd-p4-mpeg-ps`
  validates and removes this layer before calling this crate.

The patents and public format description agree on the field order and meaning.
The 48 kHz frame size follows independently from 80 sample frames × 2 channels
× 2 bytes = 320 bytes, and its duration is exactly 80 × 90,000 / 48,000 = 150
PTS ticks.

## Independently derived payload layout

Offsets below are from the first byte of the complete `private_stream_1` PES
payload supplied by `dvd-p4-mpeg-ps`:

| Offset | Size | Meaning |
| ---: | ---: | --- |
| 0 | 1 | `substream_id`; high five bits are `10100`, low three select stream 0-7 |
| 1 | 1 | number of audio frames whose first byte occurs in this PES payload |
| 2 | 2 | big-endian `first_access_unit_pointer` |
| 4 | 1 | emphasis, mute, reserved zero, and five-bit audio-frame number |
| 5 | 1 | two-bit width, two-bit rate, reserved zero, and channels-minus-one |
| 6 | 1 | dynamic-range-control value |
| 7 | ... | LPCM audio bytes |

US 5,838,874 defines the first-access pointer as a relative byte number from the
last byte of the two-byte field. Therefore pointer value 4 identifies payload
offset 7: three audio-data-information bytes are skipped after the pointer. For
a nonzero frame count:

```text
first_audio_frame_offset = 3 + first_access_unit_pointer
continuation_bytes       = first_access_unit_pointer - 4
```

The resulting origin formula is a direct combination of that documented origin
and the independently documented header shape, and is corroborated by the
mplex oracle below, whose pointers, counts, and timestamps agree with it on
every packet. The pointer is trusted only on the synchronizing packet; later
packets compare it against the accumulated 320-byte audio-frame phase and
report disagreement (see below). The pointer need not be sample-aligned
relative to the PES: PES boundaries can split any input byte.

For the supported format, each stereo sample frame occupies four bytes in the
DVD payload:

```text
left high, left low, right high, right low
```

Each channel word is signed two's-complement, most-significant byte first. The
unpacker swaps each word's bytes and preserves left/right order, producing the
companion representation `left low, left high, right low, right high`.

## Access units and timestamps

A DVD LPCM audio frame is the audio access unit used by the substream header.
At 48 kHz it contains 80 stereo sample frames (320 payload bytes) and lasts 150
90 kHz ticks.

On the first accepted PES, the header must declare at least one audio-frame
start and its pointer must identify a byte inside the payload. Bytes before the
pointed-to boundary are continuation without decoder history and are
discarded. That boundary becomes global sample zero. On later PES packets, all
audio bytes are retained, and audio-frame boundaries are derived from the
running retained-byte count alone: the next boundary lies at
`320 - (retained_bytes mod 320)` bytes, or at offset zero when the phase is
zero. Up to three bytes are retained in fixed decoder state to reconstruct a
stereo sample frame split across PES boundaries.

The header's pointer and count are compared against that derivation on every
packet. For a packet in which no audio frame starts, the expected pointer is
zero; this convention is a project rule because the substitute descriptions do
not state the zero-frame pointer value. Disagreement is reported in the packet
output together with the expected values, but it neither moves a boundary nor
rejects the packet. This tolerance is deliberate: the FFmpeg oracle below
writes a static header on every packet, and US 2008/0225658 A1 notes that
PC-authored DVD-Video can carry invalid first-access pointers. A conforming
stream, such as the mplex oracle, never sets the disagreement report.

Following H.222.0 clauses 2.4.3.6, 2.4.3.7, and 2.7.5, a PES PTS applies to an
access unit whose first byte lies in that PES. The first PTS seen anchors the
timeline at the sample containing the header's pointed byte, or at the first
sample the packet completes when the pointer is unusable. Later sample times
are derived, never accumulated with rounding:

```text
time_720khz(sample) = unwrapped_pts_90khz * 8
                    + (sample - anchor_sample) * 15
```

The API exposes this exact 1/720,000-second integer scale, along with whole 90
kHz ticks and remaining eighth-ticks. Raw input PTS values must be below 2^33.
Successive PTS values are unwrapped by their forward modular distance; a
distance of at least 2^32 is rejected as backward or ambiguous.

Every later PTS is resolved through the anchor to its nearest sample, and that
sample must have at least one byte in the packet carrying the PTS. This is the
H.222.0 containment condition applied to the timeline rather than to the
header pointer, so it holds for FFmpeg's timestamps, which mark that muxer's
own input-frame boundaries instead of DVD audio frames. The packet output
reports the resolved sample and the PTS's signed distance from that sample's
exact time in 1/720,000-second units; both oracles produce zero distance on
every packet. A PTS that resolves outside its packet is a discontinuity error,
and the caller starts a new decoder to open a new timeline. A PTS on a packet
that retains no audio bytes is rejected. All additions and multiplications are
checked.

## Supported subset and rejection rules

Accepted packets have substream ID `0xa0..=0xa7`, zero reserved bits, width code
0 (16-bit), rate code 0 (48 kHz), and channel code 1 (two channels). A decoder
is pinned to one selected low-three-bit stream number.

The crate rejects truncated headers; non-LPCM or changed substream IDs;
nonzero reserved bits; 20- or 24-bit samples; 96 kHz or reserved rate codes;
mono, multichannel, or reserved channel layouts; and any later format change.
It also rejects a synchronizing packet without a declared audio frame or with a
pointer outside the payload, out-of-range or backward PTS values, a PTS that
resolves outside its packet, a PTS on a packet without audio bytes, incomplete
final stereo sample groups, insufficient output capacity, and arithmetic
overflow. Emphasis, mute, frame number, and dynamic-range-control fields are
reported but do not alter sample words in this transport layer. Header pointer
and count disagreement after synchronization is reported, not rejected.

Synchronization trusts the first packet's pointer. A stream entered mid-way
through a muxer that writes an incorrect pointer on its first packet would
still be sample-aligned as long as that muxer's payload lengths are multiples
of four bytes, which holds for every packet the FFmpeg oracle produced; the
crate cannot detect a misaligned first pointer without the DVD Book.

## Bounded streaming and error model

`Decoder::push_packet` preflights the complete header, synchronization, PTS,
arithmetic, and required output size against a copy of its small fixed state.
Only after every check succeeds does it write caller-owned output and publish
the next state. An error therefore leaves both decoder and output unchanged;
the caller may retry with a larger buffer. Successful calls publish every
complete stereo sample frame and retain at most three input bytes. `finish`
reports a trailing partial sample group.

No payload-length-specific allocation is hidden in the crate. Memory use is
constant apart from the borrowed input and caller-owned output slices.

## Black-box corroboration and remaining ambiguity

Three executables were used only as black-box oracles, all on 2026-09-07:
FFmpeg 8.1.1, mjpegtools mplex 2.2.1 (`mplex-2 version 2.2.1`), and
dvdauthor 0.7.2. All inputs were generated for this project. The common source
was 480,000 stereo S16LE frames of a 1 kHz tone with inverted right channel,
SHA-256 `30dc3b578c1e8709cecbb0d0d80bd01f04424f245441e22f741439f39761fb6b`:

```sh
ffmpeg -f lavfi -i "sine=frequency=1000:sample_rate=48000:duration=10" \
  -af "aeval=val(0)|-val(0)" -f s16le -ar 48000 -ac 2 tone10.s16le
```

Its big-endian copy `tone10.lpcm` (`-f s16be`) has SHA-256
`eff0a0ad87641c748d476c9cce20f89f0db1c8a27de2dabbf3beded767417e07`. A
companion MPEG-2 video (`testsrc=size=720x480:rate=30000/1001:duration=10`,
`-c:v mpeg2video -b:v 2M`) has SHA-256
`08406fcf851d2d8d6ef05ea731e0805800c6d4c308b7eb72ffd6f6cc57f28f49`.

Every stream below was demultiplexed with `dvd-p4-mpeg-ps`, pushed through this
crate, and its concatenated output compared with the source input. In every
case all packets were accepted and the output was byte-identical to the
1,920,000 source bytes.

**mplex** (`mplex -f 8 -L 48000:2:16 -o mplex_av.mpg tone10.m2v tone10.lpcm`,
output SHA-256
`95a127a0f9ab5ee6ac0670570d5c0afa6280b2c6903563e06a068abdcb0efc5c`) wrote 957
LPCM packets, all carrying a PTS. Every pointer equalled the phase-derived
boundary, every count equalled the derived count, every PTS equalled the
sample-derived time of the pointed-to audio frame exactly, and the five-bit
frame number incremented per packet. This is independent corroboration of the
pointer origin, count semantics, 320-byte frame size, and 150-tick frame
duration; no disagreement report was set.

**FFmpeg** (`ffmpeg -i tone10.m2v -f s16le -ar 48000 -ac 2 -i tone10.s16le
-c:v copy -c:a pcm_s16be -f dvd ff_av.mpg`, output SHA-256
`fa88e530898732583f62d439fb38b7096977ab2e0d2e74f4529c670da4c98c04`) wrote 953
LPCM packets with the identical header `a0 07 00 04 0c 01 80` on every one:
pointer 4, count 7, frame number 12, regardless of phase. Only 117 packets
carried a PTS, each on a 1024-sample input-frame boundary rather than a DVD
audio frame; each resolved to an integer sample inside its packet with zero
deviation. The crate reported header disagreement on 940 of the 952
continuation packets; the other 12 agreed by coincidence of phase. The same
static header and PTS placement appeared when the audio was first stored in
Matroska (`tone10a.mkv`, 1 ms timebase, SHA-256
`bc8bbc05468e2d214b65cd43b45dc6c7998af3e60ecb2032baecd0872d2dd4ee`) and
remuxed with `-c:a pcm_s16be -f dvd` (output SHA-256
`ab32bb47c888ec11435aad7e46bd6ce44aeb155c07403629c4c80fd25ae763d3`); FFmpeg
regenerates audio timestamps from sample counts, so no sub-sample jitter was
observed.

**dvdauthor** (`dvdauthor -o <dir> -t <input>` then `dvdauthor -o <dir> -T`)
passed both inputs' LPCM packets through unchanged. `VTS_01_1.VOB` from the
mplex input (SHA-256
`6914c7433dc24d0df9c419cc1392c4471e6d870db815ab1ce5b9c87f7c3c7edd`) and from
the FFmpeg input (SHA-256
`5f4b6fcd420c7fd2e0cdbf7e8df9d2f8f528a40bb24138c2363ee90647f33af6`) produced
the same per-packet results as their inputs.

The inaccessible DVD Book leaves two recorded ambiguities: the mandated
zero-frame pointer value and whether deliberately discontinuous PTS should be
treated as a new timeline. The MVP chooses zero and strict continuity,
respectively. Neither choice affects packets from either oracle; both are
explicit errors or reports instead of recovery guesses.
