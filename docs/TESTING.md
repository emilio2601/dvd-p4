# Testing

Run root, fuzz, and ESP checks from `AGENTS.md`. Fixture and oracle records
follow [provenance](PROVENANCE.md). Board and disc checks cover physical
playback, output timing, and DVD compatibility.

## Fixtures and evidence

| Path | Contents |
| --- | --- |
| `testdata/generated/recipes/` | independent vector descriptions |
| `testdata/generated/streams/`, `testdata/generated/malformed/` | redistributable positive/negative streams |
| `testdata/manifests/`, `testdata/expected/` | source records, traces, tested hashes |
| `testdata/restricted/`, `testdata/commercial/` | local-only input |
| `testdata/oracle-cache/` | disposable, untracked oracle output |

Fixtures use independent tables/algorithms. Each tracked `.hex` or `.m2v`
has one manifest: path, layout, SHA-256, subset, coded/output order, frame
count, redistribution class, source kind. `manual` records a source;
`tool-generated` records generator, version, arguments. Tests verify digests
and reject unknown, duplicate, or inconsistent fields. Evidence fields:
parser `expected_trace`; decoder `expected_video_events`, error, position;
samples `visible_dimensions`, `sample_evidence_order=presentation`, keyed
`expected_frame_sha256`, or `decoder_output_sha256`.

Frame IDs: `g<group-index>:<coding-type>:<temporal-reference>`, field suffix
`:T`/`:B`; `none` means empty order. Events: `format`, `frame:<identity>`,
`stream-ended:sequence-end-code`, `stream-ended:clean-eof`. Whole, bytewise,
start-code, and partitioned inputs must agree on events, error positions,
dimensions, hashes.

Visible-frame SHA-256 covers Y, Cb, then Cr visible rows in presentation
order. Geometry follows ITU-T H.262 (02/2000), second edition, 6.1.1.2,
6.1.1.8, 6.1.3; hashing follows
[NIST FIPS 180-4](https://doi.org/10.6028/NIST.FIPS.180-4). Black-box
comparison records sample differences, maximum error, MAE, RMSE, and PSNR
by plane and overall. Use the conformance vector's prescribed tolerance.
Oracle records give executable version, command, input, layout, outcome.
Automated checks own hashes. Board `Test:` trailers give hardware, fixture,
command, outcome. Keep restricted inputs and decoded output outside Git.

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

On macOS, `diskutil list` finds whole disk paths such as `/dev/disk4`.
IOKit claims/unmounts the drive; close DVD Player and finish burns first.
See `platform/macos-scsi/README.md`. `decode-dvd` prints chapter hashes and
PTS. `play --null` checks one route and reports decode counts at CPU speed.
`--null-seconds N` limits video duration to 1–28800 seconds and reports
30-second headroom intervals. Headroom includes decoding and disc reads
after navigation setup; total elapsed time includes setup. Physical playback
checks device timing. `m2v decode` writes visible YUV420 in presentation
order; `m2v inspect` gives size/rate. Generate `reference.yuv` with a separate
decoder and record its command. Benchmarking has one warm-up.

From `fuzz/`, the separate host-only libFuzzer workspace:

```sh
sh prepare-corpus.sh
cargo fuzz run stream_parser corpus/stream_parser corpus/generated/stream_parser -- -max_len=131072 -max_total_time=600
cargo fuzz run supported_decoder corpus/supported_decoder corpus/generated/supported_decoder corpus/intra_decoder -- -max_len=131072 -max_total_time=600
cargo check --all-targets --locked
```

Syntax follows H.262 (02/2000) 6.2–6.3, 7.1–7.6. Input is at most
128 KiB, a start-code unit 64 KiB, and frames PAL size. The harness
compares chunk plans, errors, hashes, field metadata, and live slots.
The decoder owns at most three allocations and freezes once per frame.

## DVD and P4 checks

Controlled fixture: self-authored single-layer DVD-R/DVD+RW, UDF 1.02,
one title set/program, MP@ML video, 48 kHz stereo LPCM, aligned flashes/
clicks. Keep image/decoded output outside Git. Check full-title playback,
storage, PTS/audio timing, transfer/disconnect/sense recovery, stable
sector/video/PCM output, A/V offset/drift. Compare local/proxy playback on
the same drive/disc; record a `Test:` result.

`tools/ac3/`, `tools/mp2/`, and `tools/menus/` generate fixtures with
version, command, and outcome manifests. Run the P4 engine on a linear ISO:

```sh
python3 tools/menus/generate.py /private/tmp/dvd-p4-session-linear --linear
DVDP4_LINEAR_ISO=/private/tmp/dvd-p4-session-linear/menus.iso cargo test -p dvd-p4-host --test p4_engine generated_ --locked -- --ignored --nocapture
```

`tools/lpcm/generate-dvds.py` makes eight LPCM ISOs in an untracked directory.
It checks IFO/VOB attributes and decoded 20-bit samples against generated
source samples. Run the P4 engine test for each ISO:

```sh
python3 tools/lpcm/generate-dvds.py work/lpcm-dvds-example
for iso in work/lpcm-dvds-example/*/*.iso; do
  DVDP4_LPCM_ISO="$PWD/$iso" cargo test -p dvd-p4-host --test p4_engine generated_lpcm_iso_runs_complete_p4_session --locked -- --ignored
done
```

Use `dvd-p4-host play ISO --null --title 1 --chapter 1` for a local
decode check. Use `dvd-p4-host play iso:ISO --p4 usb --title 1 --chapter 1`
on the connected host for a P4 check. The 20-bit sample-pair packing follows
[US 6,112,170](https://patents.justia.com/patent/6112170), Figure 1C.

Check Linux's active sink with `wpctl inspect @DEFAULT_AUDIO_SINK@`.
[Audio formats](AUDIO_FORMATS.md) defines automatic speaker detection,
`--speaker-map FL,FR,FC,LFE,SL,SR`, `--stereo`, and P4 surround negotiation.
Ignored engine tests accept `DVDP4_AC3_ISO` (5.1 on track 2) and
`DVDP4_DTS_51_ISO` (5.1 on track 1). Generate them with
`python3 tools/ac3/generate-dvd.py` and
`python3 tools/dts/generate-dvd.py --output work/dts-51-dvd --channels 6`.

A physical MP2 DVD check on 2026-10-05 reached 6,600 coded pictures on P4;
the host reported zero audio silence or stalls.

A six-second video route with 0.25 seconds of audio exercises the open
credit-backpressure failure:

```sh
python3 tools/menus/generate.py /private/tmp/dvd-p4-session-tail --linear --audio-seconds 0.25
DVDP4_TAIL_ISO=/private/tmp/dvd-p4-session-tail/menus.iso cargo test -p dvd-p4-host --test p4_engine --features dvd-p4-ac3/f32-synthesis --locked generated_p4_audio_end_releases_long_video_tail -- --ignored --nocapture
```

Withheld video credit causes timeout after picture 20: all 12,288 audio
frames are emitted; `AUDIO_END` waits behind video. The test must detect
this timeout. See [companion](COMPANION.md) for P4 status.
