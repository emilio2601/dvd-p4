# MPEG-2 fuzz harnesses

These host-only libFuzzer targets exercise the bounded public parser and decoder
interfaces. The portable codec remains `no_std`; allocation, corpus selection,
and process-level crash handling stay in this isolated package.

The syntax under test is derived from **ITU-T Recommendation H.262 (02/2000),
second edition**, clauses 6.2 through 6.3 and 7.1 through 7.6, as indexed by
`docs/MPEG2_REFERENCES.md`. Fuzz discoveries are test evidence, not a source for
production tables or algorithms, and must be resolved from the cited
specification under `docs/PROVENANCE.md`.

Install `cargo-fuzz`, prepare disposable binary seeds from the checked-in
fixtures, then run from this directory:

```sh
sh prepare-corpus.sh
cargo fuzz run stream_parser corpus/stream_parser -- \
  -max_len=131072 -max_total_time=600
cargo fuzz run intra_decoder corpus/intra_decoder -- \
  -max_len=131072 -max_total_time=600
```

Both targets compare whole-input and content-selected chunked execution. The
historically named `intra_decoder` target exercises the complete supported
progressive decoder, including I-picture concealment-vector syntax, P-picture
prediction, reference transitions, and missing-reference errors. A panic,
allocator-bound violation, or difference in ordered events, completed frame
hashes, or typed error diagnostics is a failure. Inputs are capped at 128 KiB,
start-code units at 64 KiB, and frames by the decoder's normal PAL-sized limits.
Generated corpus mutations and crash artifacts are gitignored.
