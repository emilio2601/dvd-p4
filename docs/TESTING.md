# Testing

Use `AGENTS.md` for the root, fuzz, and ESP compile checks. Test data and
oracle records follow `docs/PROVENANCE.md`. A passing unit test does not prove
physical playback, real-time output, or DVD-Video conformance.

## Fixtures and evidence

| Path | Contents |
| --- | --- |
| `testdata/generated/recipes/` | independent vector descriptions |
| `testdata/generated/streams/`, `testdata/generated/malformed/` | redistributable positive and negative streams |
| `testdata/manifests/`, `testdata/expected/` | source records, traces, tested hashes |
| `testdata/restricted/`, `testdata/commercial/` | local-only inputs; never commit or upload |
| `testdata/oracle-cache/` | disposable, untracked oracle output |

Fixtures share no production tables or algorithms. Every tracked generated
`.hex` or `.m2v` has one manifest. The host test rejects unknown, duplicate,
incomplete, or inconsistent fields and verifies input digests. A manifest
records path, layout, SHA-256, supported-subset expectation, coded and output
orders, frame count, redistribution class, and one source kind:
`source_kind=manual` needs `source_description`; `source_kind=tool-generated`
needs generator, version, and arguments.
`expected_trace` is parser evidence. `expected_video_events` with
`expected_error` and position is decoder evidence. Sample evidence uses
`visible_dimensions`, `sample_evidence_order=presentation`, and keyed
`expected_frame_sha256` and/or aggregate `decoder_output_sha256`.

Frame identities use `g<group-index>:<coding-type>:<temporal-reference>`;
fields append `:T` or `:B`. `none` means an empty order. Event tokens include
`format`, `frame:<identity>`, `stream-ended:sequence-end-code`, and
`stream-ended:clean-eof`. Feed successful and malformed streams whole, one
byte at a time, at every start-code boundary, and in deterministic partitions.
Each plan must agree on events, exact error positions, dimensions, and hashes.

A visible-frame SHA-256 covers visible Y rows, then Cb, then Cr in presentation
order. Exclude stride and coded padding, dimensions, labels, and metadata.
Geometry follows ITU-T H.262 (02/2000), second edition, 6.1.1.2, 6.1.1.8,
6.1.3; hashing follows [NIST FIPS 180-4](https://doi.org/10.6028/NIST.FIPS.180-4). Black-box comparisons report differing
samples, maximum absolute error, MAE, RMSE, and PSNR by plane and overall.
Do not assume a tolerance. Use a conformance vector's prescribed procedure.

An automated oracle comparison records the binary name and version, command,
input digest, output layout, and outcome. The oracle is a binary-only
behavioral reference. Do not commit restricted input or decoded derivatives.
For board checks, record hardware, firmware and fixture identities, commands,
and observed results in a `Test:` trailer. Do not keep standalone output hashes
or comparison tables without an automated check that regenerates them.

## Host and fuzz commands

```sh
cargo run --release -p dvd-p4-host -- m2v inspect input.m2v
cargo run --release -p dvd-p4-host -- m2v decode input.m2v decoded.yuv
cargo run --release -p dvd-p4-host -- m2v compare input.m2v reference.yuv
cargo run --release -p dvd-p4-host -- m2v benchmark input.m2v 5
cargo run --release -p dvd-p4-host -- decode-dvd disc.iso --title 1 --chapter 9 --end-chapter 10
cargo run --release -p dvd-p4-host -- probe audio
cargo run --release -p dvd-p4-host -- probe video
cargo run --release -p dvd-p4-host -- probe link LINK
cargo run --release -p dvd-p4-host -- probe drive DRIVE
```

`decode-dvd` decodes a selected chapter range and prints hashes and timestamps.
It produces no audio or video file.

`m2v decode` writes packed, visible, presentation-order YUV420. Get dimensions
and frame rate from `m2v inspect`; raw output contains neither. Success needs
`sequence_end_code` or clean EOF after a complete frame. For a black-box
comparison, make `reference.yuv` with a separately installed decoder and record
its identity and command. One untimed warm-up precedes benchmark iterations.

`fuzz/` is a separate host-only libFuzzer workspace. From that directory:

```sh
sh prepare-corpus.sh
cargo fuzz run stream_parser corpus/stream_parser corpus/generated/stream_parser -- -max_len=131072 -max_total_time=600
cargo fuzz run supported_decoder corpus/supported_decoder corpus/generated/supported_decoder corpus/intra_decoder -- -max_len=131072 -max_total_time=600
cargo check --all-targets --locked
```

The fuzz syntax is H.262 (02/2000) clauses 6.2–6.3 and 7.1–7.6. Input is
limited to 128 KiB, a start-code unit to 64 KiB, and decoded frames to PAL
size. The decoder harness compares chunk plans, typed errors, hashes, field
metadata, and live frame slots. It requires at most three decoder-owned
allocations, no leak after drop, and one allocation and freeze per frame.
Resolve findings from the specification, not an oracle's source.

## DVD and P4 checks

The controlled DVD-Video fixture is a self-authored, unencrypted, single-layer
DVD-R or DVD+RW image with UDF 1.02, one title set and program, MP@ML video,
48 kHz 16-bit stereo LPCM, and aligned flashes and clicks. It has no menu,
CSS, region lock, subtitle, or angle. Keep the image and decoded output outside
the repository. Acceptance requires complete title playback, bounded storage,
PTS and rendered-audio scheduling, recovery from short transfer/disconnect/
sense failures, repeatable sector/video/PCM digests, and measured A/V offset
and drift. Compare local-drive and proxy playback with the same drive and
authored disc. Record the results in a `Test:` trailer.

`tools/ac3/`, `tools/mp2/`, and `tools/menus/` generate owned fixtures. Their
manifests carry authoring commands and digests. To run the complete P4 engine
on the host without a board, generate a linear fixture and set its path:

```sh
python3 tools/menus/generate.py /private/tmp/dvd-p4-session-linear --linear
DVDP4_LINEAR_ISO=/private/tmp/dvd-p4-session-linear/menus.iso cargo test -p dvd-p4-host --test p4_engine generated_ --locked -- --ignored --nocapture
```

For the known early-audio-end failure, generate a six-second video route with
0.25 seconds of audio and run the bounded-output regression:

```sh
python3 tools/menus/generate.py /private/tmp/dvd-p4-session-tail --linear --audio-seconds 0.25
DVDP4_TAIL_ISO=/private/tmp/dvd-p4-session-tail/menus.iso cargo test -p dvd-p4-host --test p4_engine --features dvd-p4-ac3/f32-synthesis --locked generated_p4_audio_end_releases_long_video_tail -- --ignored --nocapture
```

The regression currently times out when video credit is withheld after picture
20: all 12,288 audio frames are emitted, but `AudioEnd` waits behind blocked
video. Do not change the test to accept that timeout. The supported P4 path and its remaining blockers are in `docs/COMPANION.md`.
