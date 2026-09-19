# Testing

## Layers

1. Unit tests on codec kernels: bit and start-code boundaries, VLC, prediction, inverse quantization, IDCT, motion, ownership.
2. Tiny constructed streams: positive, negative, exact error positions.
3. Conformance inserts under `testdata/restricted/`, not committed or uploaded. See `testdata/restricted/README.md`.
4. Generated DVD-resolution streams with pinned commands, executable identities, and oracle evidence.
5. Good and malformed streams fed whole, bytewise, at every start-code boundary, and in deterministic input-derived partitions. Each plan must yield the declared events, hashes, digest, and dimensions.
6. Hardware parity and performance runs on the same inputs.

Fixtures stay independent of production tables and algorithms. Oracle use follows `docs/PROVENANCE.md`.

```text
testdata/generated/recipes/    vector descriptions
testdata/generated/streams/    redistributable streams
testdata/generated/malformed/  negative fixtures
testdata/manifests/            provenance and expected evidence
testdata/expected/             traces and metrics
testdata/restricted/           gitignored inserts
testdata/oracle-cache/         gitignored oracle output
testdata/commercial/           gitignored owned discs, not in CI
```

Generated data runs in public CI. Restricted vectors run only in a separate job and are not uploaded.

## Visible-frame hashes

Geometry: ITU-T H.262 (02/2000), second edition, clauses 6.1.1.2, 6.1.1.8, 6.1.3 (<https://www.itu.int/rec/T-REC-H.262-200002-S/en>). SHA-256: NIST FIPS 180-4 (<https://doi.org/10.6028/NIST.FIPS.180-4>).

A hash covers visible Y rows, then Cb, then Cr. 4:2:0 chroma is half the luma size. Padding, dimensions, labels, delimiters, and metadata are excluded. Frames and coded fields are named in coded order. Complete-frame hashes are identity-keyed in presentation order. The `mpeg2` feature `visible-hash` uses RustCrypto `sha2` 0.11 without default features, keeping `no_std`. The caller hashes a completed frame.

Hashes are regression evidence. Black-box comparison reports differing samples, max absolute error, MAE, RMSE, and PSNR per plane and overall, with no implicit tolerance. Conformance vectors keep their prescribed procedure.

## Manifest format

No schema version or comparison mode. Each manifest records stream path, layout, SHA-256, supported-subset expectation, coded and output orders, frame count, redistribution class, and a source kind:

- `source_kind=manual`: `source_description` required, `source_recipe` and `input_digest` optional.
- `source_kind=tool-generated`: generator name, version, executable SHA-256, arguments, input digest.

Facets:

- `expected_trace`: parser.
- `expected_video_events` plus `expected_error` and position: decoder.
- Sample: `visible_dimensions`, `sample_evidence_order=presentation`, then `expected_frame_sha256` (comma-separated `identity@digest` set over any frame subset) and/or `decoder_output_sha256` (aggregate over all presentation-order frames).
- Oracle: identity, command, `oracle_output_sha256`, `oracle_metrics`, comparison details. These come from the oracle, not from decoder output.

Identity: `g<group-index>:<coding-type>:<temporal-reference>`, e.g. `g0:B:1`. Fields append `:T` or `:B`. `g0:I:7:T,g0:P:7:B` builds `g0:I:7`. `none` is empty. Events: `format`, `frame:<identity>`, `stream-ended:sequence-end-code`, `stream-ended:clean-eof`.

The host integration test requires one manifest per tracked `.hex` or `.m2v` under `testdata/generated/streams/` and `testdata/generated/malformed/`. It rejects unknown, duplicate, incomplete, or inconsistent fields, verifies digests, and checks each facet independently.

## Host tools

```sh
cargo run --release -p dvd-p4-host -- decode-m2v input.m2v decoded.yuv
```

Writes packed presentation-order visible YUV420. Get dimensions and frame rate from `inspect-m2v`. Success requires `sequence_end_code` or clean EOF after a complete frame.

```sh
ffmpeg -hide_banner -loglevel error -i input.m2v -an -pix_fmt yuv420p -f rawvideo -y reference.yuv
cargo run --release -p dvd-p4-host -- compare-m2v input.m2v reference.yuv
```

Record oracle identity, executable digest, command, input digest, output layout, orders, dimensions, frame count, outcome. Do not commit restricted input or decoded output.

```sh
cargo run --release -p dvd-p4-host -- benchmark-m2v input.m2v 5
```

One untimed warm-up precedes decode-only and decode-plus-hash iterations. Record host, toolchain, profile, command, input digest, thermal controls.

## Fuzzing

`fuzz/` is a separate host-only libFuzzer workspace for H.262 (02/2000) clauses 6.2 to 6.3 and 7.1 to 7.6, indexed in `docs/MPEG2.md`. Resolve findings from the specification per `docs/PROVENANCE.md`. Install `cargo-fuzz`, then run in `fuzz/`:

```sh
sh prepare-corpus.sh
cargo fuzz run stream_parser corpus/stream_parser corpus/generated/stream_parser -- -max_len=131072 -max_total_time=600
cargo fuzz run supported_decoder corpus/supported_decoder corpus/generated/supported_decoder corpus/intra_decoder -- -max_len=131072 -max_total_time=600
cargo check --all-targets --locked
```

`prepare-corpus.sh` rebuilds only `corpus/generated/`. `corpus/stream_parser/` and `corpus/supported_decoder/` hold learned corpora. `corpus/intra_decoder/` is read-only extra input. `cargo check` is the CI compile check.

Both targets compare whole, one-byte, and input-derived chunk partitions. `supported_decoder` runs the full supported decoder in `docs/MPEG2.md`. It asserts at most three live allocations, no leak after drop, one allocation and freeze per frame, and one failed input-selected allocation in a second pass. All plans must agree on event prefix, typed error, and live-slot count. Any panic or difference in events, hashes, field headers, metadata, or diagnostics fails. Limits: 128 KiB input, 64 KiB start-code unit, PAL-sized frames. Corpora and crashes are gitignored. Record manual campaigns with a `Test:` trailer.

## Controlled DVD-Video input

The acceptance fixture is a closed single-layer DVD-R or DVD+RW image: UDF 1.02, compliant `VIDEO_TS`, one title set, one program, no menus, MP@ML video within `docs/MPEG2.md`, 48 kHz 16-bit stereo DVD LPCM, aligned flashes and clicks. CSS, region locks, subtitles, angles, and commercial input are rejected. Fixtures, manifests, media, and decoded derivatives stay outside the repository.

- [ ] Starts from insertion with no configured path or LBA.
- [ ] Plays the whole title with audible LPCM.
- [ ] Keeps drive, audio, video, parser, and frame-pool storage bounded.
- [ ] Schedules by PTS and rendered audio, not by link arrival.
- [ ] Survives clean end, short transfer, disconnect, and sense failures without losing framing.
- [ ] Reproduces sector, video, and PCM digests across proxy runs.
- [ ] Meets the flash/click A/V offset and drift tolerance.
- [ ] Direct-drive backend matches proxy traces and digests.

## Local IFO inspection

```sh
cargo run --release --locked -p dvd-p4-host -- inspect-dvd path/to/disc.iso
```

The command reads IFO files through the project UDF reader. It reports title,
chapter, PGC, program, and cell numbers. Sector ranges use the title VOB set
as their origin. It checks each range against the total size of the consecutive
VOB files. It does not execute commands or play media.

The `dvd-ifo` integration tests use synthetic byte arrays. They cover multiple
titles, shared PGCs, chapter references, all file truncations, subtable bounds,
command storage, invalid sector ranges, and one-based API indices.

Local check, 2026-09-18: `DVDP4_TEST_V1.iso`, SHA-256
`2a74434508a4af7012032de6d400dafec75616af876a51c52327e06b5e96d93a`.
Result: one title, one title set, 21 chapters, one PGC, 21 programs, 21 cells.
The final cell ends at sector 1,861,138 in a 1,861,139-sector VOB set.
The source manifest reports the same title and chapter counts. Commands and
input files are local; media is not a CI fixture. This is metadata evidence,
not a navigation or A/V test.

## Local chapter-range decode

```sh
cargo run --release --locked -p dvd-p4-host -- decode-dvd path/to/disc.iso \
  --title 1 --chapter 9 --end-chapter 10
```

Title and chapter numbers start at 1. Defaults are title 1, chapter 1, and the
last chapter of that title. `--end-chapter` is inclusive. The command performs
headless decoding. It does not open a window or an audio device. It does not
change the P4 companion protocol or add an interactive seek command.

The route uses `LinearTitle` in `docs/DVD_FORMATS.md`. UDF resolves each VOB
file. Each read stops at the file boundary, cell boundary, or 32-sector input
limit. No bytes in gaps between selected cells are read. Each selection has
fresh PS, video, audio, and timestamp state. Continuous cells keep decoder state,
including partial PCM sample groups and video reference frames. At the selected
end, the command checks PS/audio completion and drains reordered video frames.
A chapter entry that cannot decode without earlier video references fails.

Output includes selected-sector SHA-256, packed visible YUV420 SHA-256,
S16LE stereo PCM SHA-256, frame/sample counts, and first/end timestamps.
Hashes are regression evidence. They are not a conformance tolerance.
A missing initial audio or video PTS is an error. Timestamps stay in the source
timeline. No wall-clock playback or A/V synchronization claim is made.

Local checks on `DVDP4_TEST_V1.iso` (digest above), 2026-09-18:

| Selection | Video frames | LPCM sample frames | Entry continuation bytes |
| --- | ---: | ---: | ---: |
| Chapters 9-10 | 3,596 | 5,760,940 | 48 |
| Chapter 12 | 5,395 | 8,639,854 | 272 |
| Chapter 21 | 1,798 | 2,883,200 | 280 |

Chapter 12 crosses a VOB file boundary. Chapter 21 reaches the title end.
FFmpeg 8.1.1, used as a black box, reports the same video frame counts with
`-map 0:v:0 -fps_mode passthrough -f null -`. Its audio output from
`-map 0:a:0 -c:a pcm_s16le -f s16le -` has extra leading continuation bytes.
The first LPCM header's access-unit pointer gives the exact discard count in
the last column. After that discard, all PCM bytes match by SHA-256.
The independently extracted sector ranges match the command's selected-sector
hashes. No full-video pixel comparison is claimed by this check.

Manual command records, tool/input digests, and results are outside the
repository in the local test directory. Media is not committed. Unit tests
cover selection failures, inclusive endpoints, VOB mapping, split PES input,
and PCM/timestamp state across a cell boundary.

A further run from chapter 9 through title end decoded 86,313 video frames and
138,243,040 stereo PCM sample frames. It read 1,456,565 sectors, exited with
status 0, and reported no LPCM header disagreements. Its elapsed time was
129.2 seconds with hashes enabled; this is not an isolated benchmark.

## Local ISO playback

```sh
cargo run --release --locked -p dvd-p4-host -- play-dvd path/to/disc.iso \
  --title 1 --chapter 9 --end-chapter 10
```

`play-dvd` opens the default audio device and a video window. It uses the same
selection rules and decoders as `decode-dvd`. Left and Right select the previous
and next chapter. Home selects chapter 1. R restarts the current chapter. A
cycles supported audio tracks. Escape
or the window close button stops playback. The last frame stays visible at the
selected end. The controls remain active. `--chapter` sets the initial chapter;
`--end-chapter` sets the inclusive upper limit for playback and chapter controls.

The audio device clock controls video presentation. Video more than 100 ms late
is discarded. The decode worker uses a bounded channel. The window holds at
most 32 decoded pictures. When this queue is full, pending audio can start below
the usual prefill threshold. This prevents a startup wait with sparse audio
packets. A short final audio buffer also starts below that threshold.

Each chapter jump cancels the old decode, clears pending pictures and audio,
and creates fresh parser, decoder, and timestamp state. A new epoch rejects old
media that was in flight. A playback interval with no audio progress for 10
seconds returns an error. At EOF, after audio drains, a host clock completes
the final picture duration. This command does not add P4 integration, menus,
DVD VM execution, angle selection, or deinterlacing.
Space pauses playback. J/L seek by 10 seconds; Shift+J/L seek by 60 seconds.
See SEEKING.md for the index bounds and fallback behavior.
The selected audio track can use 48 kHz AC-3 (up to six channels) or 16-bit
stereo LPCM. `--audio N` selects the one-based IFO track; the default is 1.
AC-3 output uses stereo downmix and dialogue normalization.

Local check, 2026-09-18: the ISO digest in the metadata section above. On macOS,
the selected device was `MacBook Pro Speakers`. The sandbox blocked CoreAudio;
the device check ran outside the sandbox. Window checks covered a displayed
picture, resize, chapter 21 completion, R restart after EOF, a jump to chapter
20, consecutive Right/Left/Right input, Home to chapter 1, and Escape shutdown.
The completed chapter had 1,789 presented pictures, 9 late pictures discarded,
and 2,883,200 audio sample frames consumed. The audio callback recorded two
stalls, with 74.7 ms total completed stall time. The resize and concurrent test
load were not isolated. This is output and control evidence, not a measured
speaker/display synchronization result.

The headless chapters 9-10 regression retained the earlier sector, video, and
audio digests after the observer refactor. Unit tests cover cancellation with a
full channel, latest-request selection, stale media rejection, idle worker
shutdown, and decoded PCM/picture delivery to the presentation observer.


## Generated AC-3 DVD check

Run `python3 tools/ac3/generate-dvd.py` from the root with FFmpeg, dvdauthor,
and mkisofs installed. The output directory `work/ac3-dvd` must not exist.
The script makes two seconds of synthetic video and tones, with stereo and
5.1 AC-3 tracks and two chapters. Its manifest records binary versions,
commands, filter inputs, output digests, and authoring results. Generated ISO
and decoded media stay under ignored `work/`.

Local check, 2026-09-18: ISO SHA-256
`5d379346895e45ffb25dc5a2c3f23267629725002f6afd3851ba3d0eee6758cc`.
Commands used `target/release/dvd-p4-host decode-dvd work/ac3-dvd/ac3.iso
--audio N` for N=1 and N=2, then each command with `--chapter C --end-chapter C`
for C=1 and C=2. All six selections completed. Each full title produced
60 pictures and 96768 stereo sample frames. Chapter 1 discarded an incomplete
AC-3 tail of 88 bytes on track 1 and 435 bytes on track 2. Chapter 2 skipped
the initial frame continuation and reached the same final audio timestamp.
Full commands and output are in local `work/ac3-dvd/validation.json`.

`target/release/dvd-p4-host play-dvd work/ac3-dvd/ac3.iso --audio 2` used
MacBook Pro Speakers. CoreAudio required a run outside the sandbox. The player
reported 60 pictures presented, no late pictures, and 96768 audio media frames
consumed. This checks device delivery; it does not measure acoustic A/V sync.
The native window could not be inspected with the UI tool in this run.

Unit tests cover selected substream routing, one-byte PES splits, frame counts,
access-unit pointers, CRC errors, timestamp discontinuity and wrap, truncated
chapter tails, channel mismatch, dialogue gains, and stereo downmix.


## Audio track controls

`A` cycles the supported IFO tracks in number order and wraps to the first.
Unavailable tracks and unsupported formats are skipped. The three-second
notice shows the logical track number, ISO 639 language code (`UND` if absent),
codec, and source channel count. One track shows its notice without a restart.
At EOF, the choice applies to the next chapter or restart.

A change flushes the audio queue and cancels the old worker epoch. The current
picture stays visible. One new audio decoder and one video decoder read from
the current chapter, discard output before the saved audio timestamp, and
resume. PCM is cut at the next 48 kHz sample boundary. Queued old-epoch media
cannot enter the new output. Repeated changes replace the pending request.
The selected track persists across chapter controls.

This path needs no parallel audio decoders or track PCM histories. The pause
can grow with the distance from the chapter entry. A future cell or GOP seek
index can reduce that work. Catch-up has a 120-second progress timeout;
anchored playback retains the 10-second audio-progress timeout. The overlay
is a small host GPU bitmap. This change does not add an ESP32-P4 UI.

After `python3 tools/ac3/generate-dvd.py`, run the local resume check:

```sh
cargo test -p dvd-p4-host --locked generated_dvd_switch -- --ignored --nocapture
```

It switches stereo to 5.1 and back at a timestamp inside an AC-3 frame. It
checks language metadata, sample-boundary rounding, new-epoch sample indices,
and rejection of pre-target video output. It uses the generated-disc digest
and authoring manifest recorded above.


Local UI check, 2026-09-18: a 12-second variant of the same synthetic source
used chapters 0 and 6 seconds. Its authoring manifest and commands are in
`work/ac3-switch-dvd/manifest.json`. ISO SHA-256:
`920e515470a6e2ac3ab0e0295abd47a737b3aa168b6d8a49ce30b4a5a72e221b`.
`target/release/dvd-p4-host play-dvd work/ac3-switch-dvd/ac3.iso --audio 1`
ran through a temporary macOS app wrapper for UI access. A switched to French
5.1 during chapter 1. Three rapid A presses during chapter 2 returned to
English stereo. The notices showed the correct track, language, codec, and
channel count. The final resumed epoch presented 15 pictures with no drops.
A at EOF selected track 2; R retained it and presented all 180 chapter pictures
with no drops. `work/ac3-switch-dvd/validation.json` has the playback log.


## Native surround output checks

Host tests check each 5.1 speaker with independent channel impulses, including
LFE and center. They check dialogue gain, mono/stereo routes, LPCM front-pair
expansion, device-order permutations, invalid maps, six-channel queue bounds,
and sample-frame clock accounting. Device format tests reject 44.1 kHz and
channel counts other than the requested two or six. macOS-only tests expand
Apple standard layout tags and bitmaps through AudioFormatGetProperty.

The ignored `generated_dvd_switch` test runs with both two- and six-channel
output. It decodes stereo and 5.1 tracks, checks packet byte counts, and checks
sample-aligned resume after switching. It does not require an audio device.
The existing headless stereo regression hashes remain unchanged.

Automatic layout detection is currently macOS-only. Linux and other hosts
need an explicit speaker map for surround. Physical six-speaker delivery
requires a configured multichannel device; CPU and queue tests do not verify
its cables, speaker positions, or calibration.


Local device check, 2026-09-18: `work/ac3-dvd/ac3.iso` (digest in the generated
DVD section) with `target/release/dvd-p4-host play-dvd ... --audio 2`, first
with automatic output, then with `--speaker-map FL,FR,FC,LFE,SL,SR`.
MacBook Pro Speakers exposed no supported six-channel format. Both runs
reported stereo fallback, consumed 96768 audio frames, and presented all
60 pictures with no drops. The local command and output record is
`work/ac3-dvd/surround-validation.json`. The test processes were terminated
after the completion report. No physical 5.1 speaker test is claimed.

On this macOS host, the layout API test expanded standard tag `(121 << 16) | 6`
and bitmap `0x3f` into FL, FR, FC, LFE, SL, SR. Apple AudioFormatGetProperty
retained the original tag while also returning six channel descriptions.
The host uses those returned descriptions after checking status and size.

## DVD menu checks

`tools/menus/generate.py` creates project-owned test discs. It needs Python with
Pillow, the macOS Arial font, FFmpeg, spumux, dvdauthor, and mkisofs. The output
directory must not exist. Each run writes source images, authoring XML, exact
commands, tool versions and binary digests, and input/output SHA-256 hashes.
External tools are used as black boxes. Generated media stays outside Git.

```sh
python3 tools/menus/generate.py /tmp/dvd-menu-wide --aspect 16:9
python3 tools/menus/generate.py /tmp/dvd-menu-standard --aspect 4:3
DVDP4_MENU_ISO=/tmp/dvd-menu-wide/menus.iso cargo test -p dvd-p4-host \
  --bin dvd-p4-host --locked generated_menu_disc -- --ignored --nocapture
cargo run --release --locked -p dvd-p4-host -- play-disc /tmp/dvd-menu-wide/menus.iso
```

The test follows first-play, changes audio through an authored button, enters
the chapter submenu, checks its loop, starts chapter 2, returns to the menu,
and resumes. It checks decoded picture/audio counts and visible SPU pixels.
Run it once for each aspect ratio. The normal unit tests do not require media.
They cover independent command bytes, loops, malformed packet bounds, bitmap
runs, split SPU assembly, forced-action timing, and coordinate inverses.
The `dvd_menus` fuzz target covers IFO, NAV, SPU, and VM inputs.

Local checks, 2026-09-18: generated 4:3 and 16:9 discs passed the navigation
test. On macOS, the window showed a circular aspect marker and an aligned
highlight. Arrow keys, Enter, mouse activation, audio-menu selection, chapter
launch, M, Resume, resize, and Escape were checked. A resized 16:9 window
retained correct button hit-testing. Repeated two-second menu loops presented
60 pictures each with no dropped pictures in the recorded sample. These are
local output checks; they do not measure speaker/display synchronization.

The local fixture records are `/private/tmp/dvd-p4-menus-wide/manifest.json`
and `/private/tmp/dvd-p4-menus-standard/manifest.json`. The window command,
binary digest, and result are in `dvd-p4-menus-wide/window-validation.json`.
The wide fixture has a static loop; the standard fixture has a moving marker.
The current generator adds the moving marker to both aspect ratios.

| Local image | SHA-256 |
| --- | --- |
| Wide menu disc | `fae4ed166bee2b1c7385f5b806e80aa327fd59bb947760984c0b0c794de27d4f` |
| Standard menu disc | `ae73c041ad905dd7008b1f9c6f4c8858912809bff0523133814c1df8edb10d8a` |

## DVD subtitle checks

The menu generator now adds two title subtitle tracks (EN and FR). Each track
has two normal captions and one forced caption. Caption intervals are
0.5-2.0, 2.2-2.8 (forced), and 3.2-5.5 seconds. The title pre-command selects
English. Images use three colours; antialiased glyphs exceed the DVD palette
limit. The generator records failed tool runs as well as successful builds.

```sh
python3 tools/menus/generate.py /tmp/dvd-subtitles --aspect 16:9
DVDP4_SUBTITLE_ISO=/tmp/dvd-subtitles/menus.iso cargo test -p dvd-p4-host \
  --bin dvd-p4-host --locked generated_subtitle -- --ignored --nocapture
```

Repeat with `--aspect 4:3`. The generated-disc tests check IFO languages and
stream mappings, normal and forced display, selection and toggle, menu return,
and active-caption reconstruction. A bounded decode-worker channel checks
that audio and video before the saved time are discarded after a track change.
Unit tests check display start/stop, cached visibility changes, and reset.
The fuzz target includes subtitle counts and attributes.

Local checks on 2026-09-18 passed for both aspects. The 4:3 disc also passed
the menu regression. Manifests and validation logs are under
`/private/tmp/dvd-p4-subtitles-wide-v2` and
`/private/tmp/dvd-p4-subtitles-standard`. After explicit launch approval, the macOS window check passed on the wide
disc: English and French captions, S track selection, T hide/restore, and
forced display with normal captions off. A resized 16:9 window retained
subtitle placement. Escape closed the player. The wide fixture validation
record contains the window command, binary digest, and log path.

| Subtitle fixture | SHA-256 |
| --- | --- |
| wide-v2 | `53fedec81df4393193080f79dc3924e6e98befb59d065c8a3cbd94775a37fa7d` |
| standard | `786af8b9241e5e69ee7fa99764752f9fe7e74756e3f0ce620bafe7c89b603f80` |


## DVD closed-caption checks

The menu generator accepts `--captions`. It inserts independent DVD GOP
caption packets into a 29.97 fps title with B pictures. The packets exercise
CC1 through CC4, both fields, pop-on, paint-on, roll-up, and erase.

```sh
python3 tools/menus/generate.py /tmp/dvd-captions --aspect 16:9 --captions
DVDP4_CC_ISO=/tmp/dvd-captions/menus.iso cargo test -p dvd-p4-host \
  --bin dvd-p4-host --locked generated_caption -- --ignored --nocapture
```

Repeat with `--aspect 4:3`. Tests check picture display order, timestamps,
channel memories, and caption reconstruction before the resume timestamp.
The worker test also checks font rendering. Core tests use independent packet
and command bytes. The `captions` fuzz target covers packets and channel state.
See `CEA608.md` for the supported subset and font paths.

Local checks on 2026-09-18 passed for both aspects. The workspace suite passed
575 tests with 6 ignored media tests. Formatting, Clippy, and the locked fuzz
build passed. The macOS window showed all four channels. C changed channels
without a restart. Resize retained caption placement. The final font check
showed two roll-up rows. Escape closed the player. Caption and DVD subtitle
selection are independent; their text can overlap.

Fixture manifests are in `/private/tmp/dvd-p4-cc-wide/manifest.json` and
`/private/tmp/dvd-p4-cc-standard/manifest.json`. The wide directory also has
`window-validation.json` with the command, binary and font digests, and result.
The existing local disc chapter 9-10 decode retained the prior PS, video, and
audio hashes. The log is `/private/tmp/cc-regression.log`.

- PS: `dd667585219f7ec680616014361367d0039d42cb133e0ba0b0e485afbe730008`
- Video: `f7aa5cbfe0d4fa67dffe77fa3f6203a0422c0931fa5fbaa13471229740727cc6`
- Audio: `41b92a9a3ea0a4fbc97ccd5191536120357470f2fee6ec73740f81140f8f6004`

| Caption fixture | SHA-256 |
| --- | --- |
| wide | `27f436fa088004f0828af6926fcbe22a72792fc2ee0b2ee522874c7038067974` |
| standard | `1941c3256e0f562ecc1176915b9e1fc0315e7b8ee981ebb78064c957739b8185` |


## Local ISO compatibility pass

The optional local-media checks accept an ISO outside the repository:

```sh
DVDP4_COMPAT_ISO=/path/to/disc.iso cargo test -p dvd-p4-host \
  --bin dvd-p4-host --locked local_iso_ -- --ignored --nocapture
```

`local_iso_first_play_and_chapter_entries` executes first-play and samples
each title/chapter entry. Each sample stops at the next input poll after 120
pictures, or at route end. It checks increasing picture timestamps, NAV/IFO
identity, selected audio decoding, and selected subpicture rendering. It does
not traverse every button or prove that an entire title decodes. A chapter
entry uses the selected PGC pre-commands, which can redirect navigation.

`local_iso_menu_return_is_optional` checks title 1 menu return and resume.
A title with no menu domain must keep its playback and resume state. This
behavior also has a media-free test with independent IFO bytes.

Use the generated menu/subtitle/caption tests above for complete authored
button and track paths. Use `decode-dvd` without chapter limits for a full
title decode. `docs/COMPATIBILITY.md` records the 2026-09-18 local pass and
its coverage limits. These checks do not use a third-party player as an oracle.


## Local pause and time-search checks

Run the independent generated subtitle fixture with:

```sh
DVDP4_SEEK_ISO=/private/tmp/dvd-p4-seek-wide/menus.iso cargo test -p dvd-p4-host generated_time_seeks_match_linear_video_audio_and_subtitles --locked -- --ignored
DVDP4_SUBTITLE_ISO=/private/tmp/dvd-p4-seek-wide/menus.iso cargo test -p dvd-p4-host generated_subtitle_worker_resumes_with_active_caption --locked -- --ignored
```

On 2026-09-18, the 16:9 fixture passed forward, backward, start, and end
searches against linear decoding. Video and subtitle hashes matched. Audio
sample counts matched; peak AC-3 dither difference was four S16 levels.
The generated caption fixture also restored caption state with full pre-roll.

Manual macOS window checks used the local AC-3 chaptered test disc with
`play-disc` and the LPCM test disc with `play-dvd --chapter 9 --end-chapter 10`.
Pause held the picture and displayed time. Searches of 10 and 60 seconds
updated the paused preview. A backward search crossed from chapter 10 to 9.
Resume advanced video and the audio sample clock without adding the pause
interval to the displayed time. Input digests and commands are in the local
`/private/tmp/dvd-p4-seek-wide/window-validation.json` record. Media and
window captures are not repository fixtures.
