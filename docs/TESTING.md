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
