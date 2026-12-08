# Host CLI reference

Run `./target/release/dvd-p4-host` from the repository root after the
[release build](../README.md#play-a-dvd). The commands below show the
arguments that follow the executable name.

## Playback

```text
play [SOURCE] [--p4 LINK | --null [--null-seconds N]] [OPTIONS]
```

With one optical drive, omit `SOURCE` to select it automatically. With
multiple drives, give the device path. Linux accepts `/dev/srN`,
`/dev/bsg/*`, and `/dev/sg*`. macOS accepts an optical `/dev/diskN`.
For a disc image, give a path ending in `.iso`, or use `iso:PATH` for
any filename.

| Option | Effect |
| --- | --- |
| `--first-play` | Follow the disc's startup commands and menus. This is the default. |
| `--title N`, `--chapter N` | Start a title directly. Title and chapter numbers start at 1. |
| `--end-chapter N` | Play through this chapter with host decoding and device output. |
| `--audio N` | Select logical audio track 1–8. The default is 1. |
| `--stereo` | Request stereo output. |
| `--speaker-map FL,FR,FC,LFE,SL,SR` | Give the channel order for a 5.1 output device. Use one audio output option at a time. |
| `--p4 LINK` | Decode on the ESP32-P4. Give a CDC ACM tty path or `usb[:VVVV:PPPP[:SERIAL]]`. The default USB ID is `303a:4001`. |
| `--null` | Decode one navigation route on the host at decode speed. Check video, audio, navigation packs, captions, and subpictures without opening output devices. |
| `--null-seconds N` | With `--null`, stop after 1–28800 seconds of video. Report decode headroom in 30-second windows, including disc reads. |

Use either first-play or direct title/chapter selection. To check title content
with `--null`, select the title and starting chapter. P4 decoding, an end chapter,
and speaker options require device playback.

```sh
./target/release/dvd-p4-host play /dev/sr0 --null --title 1 --chapter 1 --null-seconds 60
```

For encrypted media, see [CSS key configuration](CSS.md#key-supply).

## Playback controls

| Keys | Action |
| --- | --- |
| Space, Escape | Pause or resume, quit |
| J / L, Shift+J / Shift+L | Seek back or forward 10 seconds, or 60 seconds with Shift |
| Left / Right, Home | In direct title playback, change chapter or return to chapter 1 |
| R, A | In direct title playback, restart the chapter or change audio track |
| Arrows, Enter, pointer | Select or activate a menu button |
| M | Open the root menu |
| S, T, C | Cycle subtitle tracks, toggle subtitles, cycle closed-caption channels |

## Other commands

| Command | Use |
| --- | --- |
| `kiosk [/dev/sr0]` | Start the [Linux kiosk](KIOSK.md). |
| `inspect-dvd IMAGE.iso`, `inspect-ps INPUT.mpg` | Inspect DVD metadata or an MPEG program stream. |
| `decode-dvd IMAGE.iso [--title N] [--chapter N] [--end-chapter N] [--audio N]` | Report decoded hashes and timestamps. |
| `audit-dvd SOURCE --report PATH` | Write a [DVD audit report](DVD_AUDIT.md). |
| `m2v inspect INPUT.m2v` | Inspect an MPEG-2 elementary stream. |
| `m2v decode INPUT.m2v OUTPUT.yuv` | Write visible frames in presentation order as planar YUV420. |
| `m2v compare INPUT.m2v REFERENCE.yuv` | Compare decoded frames with a raw reference. |
| `m2v benchmark INPUT.m2v [ITERATIONS]` | Time the decode. The default is three iterations. |
| `probe audio`, `probe video`, `probe drive DRIVE` | Check a host output device or optical drive. |
| `probe link LINK`, `probe throughput LINK` | Check the P4 connection or measure link throughput. |
| `serve LINK DRIVE` | Serve the drive over the [companion link](COMPANION.md). |
