# Testing

Run checks from `AGENTS.md`; follow [provenance](PROVENANCE.md).

## Fixtures and evidence

| Path | Contents |
| --- | --- |
| `testdata/generated/recipes/` | Independent vector descriptions |
| `testdata/generated/streams/`, `testdata/generated/malformed/` | Redistributable syntax and malformed inputs |
| `testdata/mpeg2_catalog.rs`, `testdata/expected/` | Typed MPEG-2 cases and tested hashes |
| `testdata/restricted/`, `testdata/commercial/` | Local-only input |
| `testdata/oracle-cache/` | Untracked, disposable oracle output |

Each tracked MPEG-2 `.hex`/`.m2v` input has one catalog entry: SHA-256,
coded picture order, and header/pixel/error expectations. Comments name
recipes or versioned generator commands. Tests verify the catalog and stream
partitions; a host bytewise case checks the `Read` adapter.

DTS tests check digests and per-channel PCM in both precisions.
`tools/dts/pcm-oracle.py --write` replaces sampled oracle files; reproduction
commands are in [audio formats](AUDIO_FORMATS.md).

Visible-frame SHA-256 covers visible Y/Cb/Cr rows in presentation order:
H.262 (02/2000), second edition, 6.1.1.2/6.1.1.8/6.1.3, and
[NIST FIPS 180-4](https://doi.org/10.6028/NIST.FIPS.180-4). Compare sample
error, MAE, RMSE, and PSNR per plane/overall using the vector tolerance.
Record oracle version, command, input, layout, and result as required by
[provenance](PROVENANCE.md).

## Host and fuzz commands

```sh
cargo run --release -p dvd-p4-host -- m2v inspect input.m2v
cargo run --release -p dvd-p4-host -- m2v decode input.m2v decoded.yuv
cargo run --release -p dvd-p4-host -- m2v compare input.m2v reference.yuv
cargo run --release -p dvd-p4-host -- m2v benchmark input.m2v 5
cargo run --release -p dvd-p4-host -- decode-dvd disc.iso --title 1 --chapter 9 --end-chapter 10
cargo run --release -p dvd-p4-host -- play disc.iso --null --title 1 --chapter 9 --audio 1
cargo run --release -p dvd-p4-host -- play disc.iso --null --title 1 --chapter 1 --null-seconds 600
cargo run --release -p dvd-p4-host -- probe audio
cargo run --release -p dvd-p4-host -- probe video
cargo run --release -p dvd-p4-host -- probe link LINK
cargo run --release -p dvd-p4-host -- probe drive DRIVE
```

On macOS, `diskutil list` finds optical disks such as `/dev/disk4`.
IOKit claims/unmounts them; close DVD Player and finish burns first
(`platform/macos-scsi/README.md`). `decode-dvd` reports hashes/PTS.
`play --null --null-seconds N` permits 1–28800 seconds and reports headroom
per 30 seconds, including reads/decode but excluding navigation setup.
`m2v decode` writes visible presentation-order YUV420. Generate reference
YUV with a separate decoder and record its command. Benchmarks warm up once.

From the separate host-only `fuzz/` workspace:

```sh
sh prepare-corpus.sh
cargo fuzz run stream_parser corpus/stream_parser corpus/generated/stream_parser -- -max_len=131072 -max_total_time=600
cargo fuzz run supported_decoder corpus/supported_decoder corpus/generated/supported_decoder corpus/intra_decoder -- -max_len=131072 -max_total_time=600
cargo check --all-targets --locked
```

Harness syntax follows H.262 (02/2000), 6.2–6.3/7.1–7.6. Bounds: 128 KiB
input, 64 KiB start-code units, PAL frames. Compare chunk plans, errors,
hashes, field metadata, and live slots. The decoder owns at most three
allocations and freezes once per frame.

## Linux display checks

Linux tries EGL then GLES 2.0, using RGBA when R8 is absent.
`probe video` reports renderer/version; `llvmpipe` is software. On X11:

```sh
DISPLAY=:0 XAUTHORITY="$HOME/.Xauthority" XDG_RUNTIME_DIR=/run/user/1000 \
  ./target/release/dvd-p4-host probe video
```

Composite detection uses RandR type, then DRM connector ID, then X11
`Composite-*` only when type metadata is absent. Ambiguous matches fail.
Logs show `randr`, `drm`, `name-fallback`, or `override`.
`DVDP4_COMPOSITE_OUTPUT=NAME` requires an active monitor. Composite fills
that monitor and assumes 4:3. Pixel aspect is `(4*h)/(3*w)`: 8:9 at
720x480; 16:15 at 720x576. Other outputs use square pixels. A 16:9 source
uses 720x360/432. Video, overlays, and pointers share the viewport.
Use `xrandr --verbose` and
`xdotool search --onlyvisible --name dvd-p4 getwindowgeometry --shell`.
TV-aspect overrides and overscan calibration are unsupported.

Sources: [Winit 0.30 Borderless](https://docs.rs/winit/0.30.13/winit/window/enum.Fullscreen.html),
[RandR 1.3 §§5, 7, 7.1, 9.2](https://xorg.freedesktop.org/archive/current/doc/randrproto/randrproto.txt),
and Linux v6.12 UAPI `drm_mode_get_connector`/`DRM_IOCTL_MODE_GETCONNECTOR`.
The DRM query provides one mode buffer; it neither forces a probe nor
changes display state. The active CRTC mode's `Interlace` flag determines
scan structure, polled once per second. Other window systems report
`Unknown`. 480i has 30000/1001 frames and 60000/1001 fields per second;
576i has 25 frames and 50 fields per second.

Local output retains full cadence; P4 carries field flags and duration.
Pause holds fields; epoch reset discards them. Interlaced samples use bob
except at native interlaced fullscreen, which updates retained parity rows.
Filtering stays within a field and viewport bounds are even.

Sampling: H.262 (02/2000), second edition, 6.1.1.8, Figures 6-1–6-4.
Top chroma centers are at luma rows 4k+0.5, bottom at 4k+2.5. Cadence:
7.12/8.2.1. Bob and filtering are project policy.
`probe video` reads a generated 720x480 GPU target and fails on incorrect
bob/progressive output, field order, retained menus, first fields, paused
previews, luma/chroma parity, chroma positions, or letterboxing. It requires
an active display. Pixel checks do not verify CRT phase, vertical blank,
or rate conversion; logs state `field_phase=unverified`.

Presentation uses `std::time::Instant`. CPAL predicted-playback minus
callback time supplies device latency in that domain
([CPAL 0.18.2 OutputStreamTimestamp](https://docs.rs/cpal/0.18.2/cpal/struct.OutputStreamTimestamp.html)).
This tolerates device-clock reset on resume. Regressed sample counters still
fail. Without hardware pause, callbacks emit silence and retain media.
Epoch reset holds PCM until prefill; other backend errors stop playback.

## Generated DVD and P4 checks

Generators use black-box authoring binaries. Keep output outside Git.
`tools/menus/generate.py` needs Python/Pillow, FFmpeg, dvdauthor, spumux,
mkisofs, and its configured macOS Arial path. Caption syntax fixtures have
source records in `testdata/generated/captions/README.md`; the `.m2v` file
contains timing headers only.

```sh
python3 tools/menus/caption-fixtures.py --check
```

```sh
python3 tools/menus/generate.py /tmp/dvd-caption-menu --captions
DVDP4_CC_ISO=/tmp/dvd-caption-menu/menus.iso cargo test -p dvd-p4-host --bin dvd-p4-host --locked generated_caption_disc_reorders_and_reconstructs -- --ignored
python3 tools/menus/generate.py /tmp/dvd-caption-linear --captions --linear
DVDP4_LINEAR_CC_ISO=/tmp/dvd-caption-linear/menus.iso cargo test -p dvd-p4-host --test p4_engine --locked generated_p4_caption_seek_uses_local_restart -- --ignored
```

The second test is a host mock of the P4 engine. `play --null` reports
caption entries, resets, and nonempty memories, without text. For a bounded
drive check, supply keys as in [CSS](CSS.md):

```sh
cargo run -p dvd-p4-host --release --locked -- play /dev/sr0 --null --title 1 --chapter 2 --null-seconds 30
```

A complete linear P4 session can run against generated media:

```sh
python3 tools/menus/generate.py /private/tmp/dvd-p4-session-linear --linear
DVDP4_LINEAR_ISO=/private/tmp/dvd-p4-session-linear/menus.iso cargo test -p dvd-p4-host --test p4_engine generated_iso_runs_complete_p4_session --locked -- --ignored --nocapture
```

`tools/lpcm/generate-dvds.py` makes eight ISOs and checks IFO/VOB attributes
and 20-bit samples against generated sources. Two-sample packing follows
[US 6,112,170 Figure 1C](https://patents.justia.com/patent/6112170).

```sh
python3 tools/lpcm/generate-dvds.py work/lpcm-dvds-example
for iso in work/lpcm-dvds-example/*/*.iso; do
  DVDP4_LPCM_ISO="$PWD/$iso" cargo test -p dvd-p4-host --test p4_engine generated_lpcm_iso_runs_complete_p4_session --locked -- --ignored
done
```

Use `dvd-p4-host play ISO --null --title 1 --chapter 1` locally, or
`dvd-p4-host play iso:ISO --p4 usb --title 1 --chapter 1` with a board.
For surround, inspect `wpctl inspect @DEFAULT_AUDIO_SINK@`; see
[audio formats](AUDIO_FORMATS.md) for `--speaker-map FL,FR,FC,LFE,SL,SR`
and `--stereo`. Ignored tests accept `DVDP4_AC3_ISO` (track 2, 5.1) and
`DVDP4_DTS_51_ISO` (track 1, 5.1). Generate with
`python3 tools/ac3/generate-dvd.py` and
`python3 tools/dts/generate-dvd.py --output work/dts-51-dvd --channels 6`.

Check early audio EOF under video-credit backpressure:

```sh
python3 tools/menus/generate.py /private/tmp/dvd-p4-session-tail --linear --audio-seconds 0.25
DVDP4_TAIL_ISO=/private/tmp/dvd-p4-session-tail/menus.iso cargo test -p dvd-p4-host --release --test p4_engine --features dvd-p4-ac3/f32-synthesis --locked generated_p4_audio_end_releases_long_video_tail -- --ignored --nocapture
```

Require 180 pictures and 12,288 audio frames within 60 seconds. One run
holds video credit after picture 20 until AUDIO_END. Compare synthetic
clear/encrypted pixels and PCM across two device borrows:

```sh
python3 tools/css/generate.py --encrypt-iso /private/tmp/dvd-p4-session-tail/menus.iso /private/tmp/dvd-p4-session-tail/encrypted.iso
DVDP4_TAIL_ISO=/private/tmp/dvd-p4-session-tail/menus.iso DVDP4_CSS_ISO=/private/tmp/dvd-p4-session-tail/encrypted.iso cargo test -p dvd-p4-host --release --test p4_engine --features dvd-p4-ac3/f32-synthesis --locked generated_p4_supplied_key_playback_matches_clear_route_across_restarts -- --ignored
```

`python3 tools/menus/still-fixtures.py --check` verifies synthetic DSI
boundaries. Engine tests keep input open until the still reaches output.
They check early output before audio/EOF, retained P references, no duplicate
picture, bad continuation slices, reference bounds, and clock/field behavior.

## Local audio tails and physical checks

[Companion](COMPANION.md) defines empty-PCM clock handoff and watchdogs.
Due pictures precede retained-field redraws. Each swap ends a turn; the next
reads a fresh clock. Overdue fields redraw only the last due unit. Audio EOF
precedes delayed-video flush. Final sample indices distinguish post-EOF
silence from underruns. The forward path never scans backwards.

```sh
python3 tools/menus/generate.py /private/tmp/dvd-p4-host-audio-tail --linear --video-seconds 20 --audio-seconds 0.25
DVDP4_HOST_TAIL_ISO=/private/tmp/dvd-p4-host-audio-tail/menus.iso cargo test --locked -p dvd-p4-host --bin dvd-p4-host generated_forward_worker_reports_audio_end_and_tail_seek -- --ignored --nocapture
```

The worker requires 600 pictures, one final sample count, audio EOF before
video flush, and a seek after audio. On Linux X11:

```sh
DISPLAY=:0 XAUTHORITY=/home/emilio/.Xauthority XDG_RUNTIME_DIR=/run/user/1000 python3 tools/menus/check-local-tail.py ./target/release/dvd-p4-host /private/tmp/dvd-p4-host-audio-tail/menus.iso /private/tmp/dvd-p4-host-tail-results
```

With `xdotool`, check direct/navigation completion, pause, seek, 600 pictures,
zero startup-to-EOF drops, and no timeout/clock error. Renderer setup must
precede audio. Results contain commands, counters, and logs.

For physical checks use a self-authored single-layer DVD-R/DVD+RW: UDF 1.02,
one title set/program, MP@ML video, 48 kHz stereo LPCM, aligned flashes and
clicks. Check full-title output, PTS/audio timing, disconnect/sense recovery,
sector/video/PCM stability, A/V offset and drift. Compare local/proxy paths
on the same drive/disc and record a `Test:` trailer.

Build private CSS credentials with the P4 helper, flash, then run
`dvd-p4-host play /dev/sr0 --p4 usb --stereo`. Watch UART stack/memory
counters through menus and restarts. See the [P4 guide](../platform/esp32p4/README.md).
Generated tests do not establish complete real-time disc playback or CRT
field phase. Those require physical checks.
