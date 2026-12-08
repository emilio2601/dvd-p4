# Testing

## From a fresh clone

From the repository root, use the pinned Rust 1.98.0 toolchain and Python
3.10+. Debian and Ubuntu need `libasound2-dev` and `pkg-config`. On macOS,
install the Apple SDK, `xcrun`, and libclang for the
[drive backend](../platform/macos-scsi/README.md). These tests run without a disc, display, or P4.

```sh
cargo fmt --all -- --check
cargo test --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```

[CI](../.github/workflows/ci.yml) also checks fused MPEG-2 coefficient decoding.

```sh
cargo test -p dvd-p4-host --test oracle_vectors --features dvd-p4-mpeg2/fused-coefficients --locked
```

## Checked-in fixtures and fuzzing

| Path | Contents |
| --- | --- |
| `testdata/generated/recipes/` | Descriptions of the generated MPEG-2 cases |
| `testdata/generated/streams/`, `testdata/generated/malformed/` | Redistributable coded streams and malformed inputs |
| `testdata/mpeg2_catalog.rs`, `testdata/expected/` | Coded picture order, expected headers, pixels or errors, and hashes |
| `testdata/restricted/`, `testdata/commercial/` | Local inputs supplied separately |
| `testdata/oracle-cache/` | Disposable local output from reference decoders |

MPEG-2 tests vary the chunk size down to one-byte reads. To check pixels,
supply an independent planar YUV420 decode in presentation order.

```sh
cargo run --release -p dvd-p4-host -- m2v compare input.m2v reference.yuv
```

The MPEG-2 hashes cover visible Y, Cb, and Cr rows in presentation order. Report
per-plane and overall MAE, RMSE, PSNR, and sample error against the vector
tolerance. Record the oracle version, command, input, layout, and result
per [provenance](PROVENANCE.md). H.262 (02/2000), second edition,
§§6.1.1.2, 6.1.1.8 and 6.1.3 define the sample layout. SHA-256 follows
[FIPS 180-4](https://doi.org/10.6028/NIST.FIPS.180-4).

DTS tests verify input digests and independent per-channel PCM samples.
`python3 tools/dts/pcm-oracle.py --write` replaces these [reference samples](AUDIO_FORMATS.md).

To verify the [caption wrappers and timing headers](../testdata/generated/captions/README.md)
and the DSI still-picture boundaries, run the generators in check mode.

```sh
python3 tools/menus/caption-fixtures.py --check
python3 tools/menus/still-fixtures.py --check
```

The fuzz workspace pins nightly Rust. To run the harnesses, install
`cargo-fuzz` and `xxd` (for seeding the corpus).

```sh
cd fuzz
cargo check --all-targets --locked
sh prepare-corpus.sh
cargo fuzz run stream_parser corpus/stream_parser corpus/generated/stream_parser -- -max_len=131072 -max_total_time=600
cargo fuzz run supported_decoder corpus/supported_decoder corpus/generated/supported_decoder corpus/intra_decoder -- -max_len=131072 -max_total_time=600
```

The harnesses check H.262 (02/2000), §§6.2–6.3 and 7.1–7.6, with 128 KiB
inputs, 64 KiB start-code units, and PAL picture limits. They compare errors,
metadata, hashes, and frame lifetimes across chunk sizes (three live
allocations, one freeze per output frame).

## Host tests with a generated ISO

Run these recipes from the repository root. The menu generator needs an
unused output path, Python/Pillow, FFmpeg, dvdauthor, spumux, mkisofs, and
`/System/Library/Fonts/Supplemental/Arial.ttf`. Generated ISOs work on Linux
and macOS. The `p4_engine` test target runs the P4 engine on the host with
an ISO-backed drive and simulated output.

### Menus, captions, and title playback

The menu disc exercises caption reordering. The linear discs check caption
restoration on seek and a complete P4 session through the final audio sample.

```sh
python3 tools/menus/generate.py /tmp/dvd-caption-menu --captions
DVDP4_CC_ISO=/tmp/dvd-caption-menu/menus.iso \
  cargo test -p dvd-p4-host --bin dvd-p4-host --locked generated_caption_disc_reorders_and_reconstructs -- --ignored

python3 tools/menus/generate.py /tmp/dvd-caption-linear --captions --linear
DVDP4_LINEAR_CC_ISO=/tmp/dvd-caption-linear/menus.iso \
  cargo test -p dvd-p4-host --test p4_engine --locked generated_p4_caption_seek_uses_local_restart -- --ignored

python3 tools/menus/generate.py /tmp/dvd-session-linear --linear
DVDP4_LINEAR_ISO=/tmp/dvd-session-linear/menus.iso \
  cargo test -p dvd-p4-host --test p4_engine --locked generated_iso_runs_complete_p4_session -- --ignored
```

### Audio formats

Eight LPCM discs exercise IFO/VOB attributes and 20-bit sample packing per [US 6,112,170, Figure 1C](https://patents.justia.com/patent/6112170).

```sh
python3 tools/lpcm/generate-dvds.py work/lpcm-dvds-example
for iso in work/lpcm-dvds-example/*/*.iso; do
  DVDP4_LPCM_ISO="$PWD/$iso" cargo test -p dvd-p4-host --test p4_engine --locked generated_lpcm_iso_runs_complete_p4_session -- --ignored
done
```

Check six-channel output with AC-3 track 2 and DTS track 1.

```sh
python3 tools/ac3/generate-dvd.py
DVDP4_AC3_ISO="$PWD/work/ac3-dvd/ac3.iso" \
  cargo test -p dvd-p4-host --test p4_engine --locked generated_ac3_51_iso_uses_six_channel_p4_output -- --ignored
python3 tools/dts/generate-dvd.py --output work/dts-51-dvd --channels 6
DVDP4_DTS_51_ISO="$PWD/work/dts-51-dvd/dts.iso" \
  cargo test -p dvd-p4-host --test p4_engine --locked generated_dts_51_iso_uses_six_channel_p4_output -- --ignored
```

### Video that outlasts audio

With six seconds of video and 0.25 seconds of AC-3, the P4 engine must emit
180 pictures and 12,288 PCM frames. One case withholds video credit after
picture 20 until `AUDIO_END`. Its final sample index distinguishes post-EOF
silence from underruns. See [companion timing](COMPANION.md#runtime-and-output).

```sh
python3 tools/menus/generate.py /tmp/dvd-session-tail --linear --audio-seconds 0.25
DVDP4_TAIL_ISO=/tmp/dvd-session-tail/menus.iso \
  cargo test -p dvd-p4-host --release --test p4_engine --locked generated_p4_audio_end_releases_long_video_tail -- --ignored
```

Compare pixels and PCM from the clear and synthetically encrypted routes. Each
route opens the drive twice, with a 60-second deadline per run.

```sh
python3 tools/css/generate.py --encrypt-iso /tmp/dvd-session-tail/menus.iso /tmp/dvd-session-tail/encrypted.iso
DVDP4_TAIL_ISO=/tmp/dvd-session-tail/menus.iso DVDP4_CSS_ISO=/tmp/dvd-session-tail/encrypted.iso \
  cargo test -p dvd-p4-host --release --test p4_engine --locked generated_p4_supplied_key_playback_matches_clear_route_across_restarts -- --ignored
```

For the local player, use a 20-second title. The worker test checks 600
pictures, audio EOF before delayed-video flush, and seeking into the silent
part. Keep this image for the X11 test below.

```sh
python3 tools/menus/generate.py /tmp/dvd-host-tail --linear --video-seconds 20 --audio-seconds 0.25
DVDP4_HOST_TAIL_ISO=/tmp/dvd-host-tail/menus.iso \
  cargo test -p dvd-p4-host --bin dvd-p4-host --locked generated_forward_worker_reports_audio_end_and_tail_seek -- --ignored
```

## Linux display and audio output

Build the player at the repository root. Run the probe from a shell in
the graphical session so it inherits the display credentials. On X11 these
include `DISPLAY` and, when set, `XAUTHORITY` and `XDG_RUNTIME_DIR`.

```sh
cargo build --release --locked -p dvd-p4-host
./target/release/dvd-p4-host probe video
```

The probe reads a 720×480 GPU target and checks bob, field order, chroma,
letterboxing, menu stills, pause previews, and deferred frame uploads.
`llvmpipe` indicates software rendering. Linux prefers EGL with desktop GL,
then GLES 2.0. Textures fall back to RGBA if R8 is unavailable.

In native interlaced fullscreen, the local player submits one pending field
per swap and retains the opposite parity. On progressive output, a due
picture takes priority and overdue repeats can coalesce. Each swap returns
to the loop for a fresh clock reading. Pause holds the fields. An epoch
change discards them. P4 pictures carry field flags and duration.

On X11, the active CRTC's `Interlace` flag supplies scan structure. Other
window systems report `Unknown`. 480i has 30000/1001 frames and 60000/1001
fields per second. 576i has 25 frames and 50 fields per second. Chroma centres
fall at luma rows 4k+0.5 (top) and 4k+2.5 (bottom). Filtering stays within a
field and viewport bounds are even. See H.262 (02/2000), second edition,
§6.1.1.8, Figures 6-1–6-4, and §§7.12/8.2.1. CRT phase, vertical blank,
and rate conversion require a physical check (`field_phase=unverified`).

Inspect composite output with `xrandr --verbose` and
`xdotool search --onlyvisible --name dvd-p4 getwindowgeometry --shell`.
Detection uses RandR type, DRM connector ID, then a `Composite-*` name when
type metadata is absent. Ambiguous matches fail. The log reports `randr`,
`drm`, `name-fallback`, or `override`. Set `DVDP4_COMPOSITE_OUTPUT=NAME` to
select an active monitor.

Composite fills a 4:3 screen. Pixel aspect `(4*h)/(3*w)` gives 8:9 at
720×480 or 16:15 at 720×576. A 16:9 picture occupies 720×360 or 720×432.
Overlays and pointers share the video viewport. Other outputs use square
pixels. The DRM query reads one mode buffer and preserves the display mode.
See [Winit 0.30 Borderless](https://docs.rs/winit/0.30.13/winit/window/enum.Fullscreen.html),
[RandR 1.3 §§5, 7, 7.1, 9.2](https://xorg.freedesktop.org/archive/current/doc/randrproto/randrproto.txt),
and Linux v6.12 UAPI `drm_mode_get_connector`/`DRM_IOCTL_MODE_GETCONNECTOR`.

With X11, audio output, and `xdotool`, use the 20-second ISO to check
uninterrupted playback, pause, and a seek past audio EOF. The script records
commands and counters and checks for dropped pictures and clock errors.

```sh
python3 tools/menus/check-local-tail.py ./target/release/dvd-p4-host /tmp/dvd-host-tail/menus.iso /tmp/dvd-host-tail-results
```

The host adds CPAL output latency (playback minus callback time) to its
monotonic clock. Device time may reset on resume. Regressing sample counts
fail. Software pause retains queued PCM and emits silence. An epoch reset
holds PCM until prefill. See
[CPAL 0.18.2 OutputStreamTimestamp](https://docs.rs/cpal/0.18.2/cpal/struct.OutputStreamTimestamp.html).
For a surround test, inspect the PipeWire sink with
`wpctl inspect @DEFAULT_AUDIO_SINK@` and check the [speaker map](AUDIO_FORMATS.md).

## Optical drive and ESP32-P4

Use a self-authored single-layer DVD-R/DVD+RW with UDF 1.02, one title set
and program, MP@ML video, 48 kHz stereo LPCM, and synchronized flashes and
clicks. On macOS, find the drive with `diskutil list` and close DVD Player. See [macOS drive access](../platform/macos-scsi/README.md).

On Linux, decode the first 30 seconds of title 1 without opening output
devices. The report includes decode headroom and caption counts.

```sh
cargo run -p dvd-p4-host --release --locked -- play /dev/sr0 --null --title 1 --chapter 1 --null-seconds 30
```

For a board check, [flash the playback firmware](../platform/esp32p4/README.md),
then run `./target/release/dvd-p4-host play disc.iso --p4 usb --title 1 --chapter 1`.
For encrypted discs, configure [CSS keys](CSS.md#key-supply) for the decoder
under test. Compare host and P4 playback on the same drive and disc. For
stereo on Linux, run `./target/release/dvd-p4-host play /dev/sr0 --p4 usb --stereo`.
Watch UART stack and memory counters through menus and restarts.

Check full-title output, PTS, A/V offset and drift, disconnect and sense
recovery, and consistent sectors, pictures, and PCM. Record the disc,
hardware, command, and outcome in a `Test:` trailer.
