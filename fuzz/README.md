# MPEG-2 fuzz harnesses

These host-only libFuzzer targets exercise the bounded public parser and decoder
interfaces. The portable codec remains `no_std`; allocation, corpus selection,
and process-level crash handling stay in this isolated package.

The syntax under test is derived from **ITU-T Recommendation H.262 (02/2000),
second edition**, clauses 6.2 through 6.3 and 7.1 through 7.6, as indexed by
`docs/MPEG2_REFERENCES.md`. This includes the supported progressive and
interlaced-sequence frame- and field-picture paths through both dual-prime
modes.
Fuzz discoveries are test evidence,
not a source for production tables or algorithms, and must be resolved from
the cited specification under `docs/PROVENANCE.md`.

Install `cargo-fuzz`, prepare disposable binary seeds from the checked-in
fixtures, then run from this directory:

```sh
sh prepare-corpus.sh
cargo fuzz run stream_parser \
  corpus/stream_parser corpus/generated/stream_parser -- \
  -max_len=131072 -max_total_time=600
cargo fuzz run progressive_decoder \
  corpus/progressive_decoder corpus/generated/progressive_decoder \
  corpus/intra_decoder -- \
  -max_len=131072 -max_total_time=600
```

`prepare-corpus.sh` rebuilds only `corpus/generated/` from tracked fixtures via
a complete staging directory. It leaves the writable learned corpora under
`corpus/stream_parser/` and `corpus/progressive_decoder/` untouched. The legacy
`corpus/intra_decoder/` directory remains an additional read-only input to the
renamed decoder target, so existing discoveries continue to contribute coverage.

Both targets compare whole-input, one-byte, and full-input-derived variable
chunk partitions. The historically named `progressive_decoder` target now
exercises the complete supported decoder, including progressive
regressions, interlaced-sequence frame pictures, frame and field prediction,
field DCT, paired field pictures, first-field self-reference, 16x8 and
dual-prime field prediction, frame-picture dual-prime, typed picture-display and
copyright metadata, opaque camera/ITU-T extension skipping, frame- and
field-picture concealment-vector syntax
in I/P/B pictures, P/B prediction, two-anchor transitions, presentation reordering, and
missing-reference errors. Its
no-copy instrumented frame store also compares allocation, freeze, and
peak-live-slot observations. It asserts at most three decoder-owned live
allocations, no leak after decoder drop, and on successful streams exactly one
allocation and freeze per complete frame (including each field pair). A
deterministic input-selected allocation attempt
is failed in a second pass, and all chunk plans must agree on the emitted-event
prefix, typed error, and final live-slot count. A
panic or difference in ordered format, frame, or end events, completed frame
hashes, both field headers and metadata, or typed error diagnostics is a
failure. Inputs are capped at
128 KiB, start-code units at 64 KiB, and frames by the decoder's normal
PAL-sized limits. Generated corpus mutations and crash artifacts are gitignored.

The fuzz package is a separate workspace. Compile both targets without starting
a campaign using the same check run by CI:

```sh
cargo check --all-targets --locked
```
