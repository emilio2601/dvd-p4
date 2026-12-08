# Agents

Read `docs/PROVENANCE.md` before media, codec, filesystem, or DVD work.

- Do not inspect or copy DVD, player, or codec source.
- Use binaries only as black-box oracles. Commit an oracle result only when an
  automated test or checked-in tool reproduces it. Store hashes only when
  automated code verifies them.
- Derive code and tables from permitted specs. Cite document, edition, clause.
- Do not commit restricted standards, commercial media, or decoded derivatives.
- Keep codec and media crates `no_std`. Platform crates own I/O, threads, clocks, logging, allocation.
- Scalar kernels are the reference. Keep clean boundaries for SIMD/DSP paths, validate them against it. Isolate unsafe and arch code.
- Fixtures share no production tables or algorithms.
- Own non-overlapping areas. Serialize shared API and decode-path edits.
- Preserve unrelated changes. No broad rewrites.
- Write documentation in ASD-STE100 Simplified Technical English. State what a thing is. Keep commands, paths, limits, and clause citations.
- Conventional Commit subjects: `<type>(<scope>): <summary>` scoped, `<type>: <summary>` repo-wide. Imperative, max 72 chars. Types: `feat`, `fix`, `test`, `docs`, `refactor`, `perf`, `build`, `ci`, `chore`. Body only for non-obvious decisions, constraints, pins, provenance, limitations: why, not the diff.
- Record manual checks CI does not cover in a `Test:` trailer.

## Work economy

- Choose the simplest solution that meets the requested behavior.
  Do not add stronger guarantees without a concrete need.
- Create records, tools, hashes, or memories only when they have
  a concrete consumer and affect a decision. Do not create a
  consumer merely to justify keeping an artifact.
- Reuse existing build outputs and environments. Rebuild from
  scratch only to investigate a specific suspected build problem.
- Retry a failed or stalled operation only when something changed
  or the retry tests a new hypothesis.
- Document current behavior, commands, limits, and non-obvious
  decisions. Remove duplicate explanations and project history.

## Documentation budget

The maintained guides have a combined limit of 112,640 UTF-8 bytes (110 KiB).
`docs/CLI.md` adds 4,096 bytes for the host command reference to the prior
108,544-byte total.
`docs/KIOSK.md` has 2,048 bytes for native kiosk commands, controls, and limits.
This adds 2,048 bytes to the prior 106,496-byte total.
The existing set has an allowance of 88,718 bytes. This includes an additional 8,192 bytes
for `docs/DVD_NAVIGATION.md` and 8,192 bytes for `docs/TESTING.md`, for
navigation source references and reproducible display/playback commands.
Historical run narratives and repeated descriptions are removed first.
`docs/CSS.md` has 9,586 bytes. `docs/DVD_AUDIT.md` has 8,192 bytes for the
read-only audit commands, report format, and limits. The total increase is
24,576 bytes over the prior 81,920-byte limit. Other allowances do not change.

The existing set is `README.md`, `platform/esp32p4/README.md`, and these
files under `docs/`: `ARCHITECTURE.md`, `AUDIO_FORMATS.md`, `COMPANION.md`,
`DVD_NAVIGATION.md`, `MPEG2.md`, `PROVENANCE.md`, `SEEKING.md`, `TESTING.md`.
Agent instructions and skills are outside this count.

A distinct topic can have a new guide. Choose its allowance before drafting
and record the corresponding total increase here. Existing guides keep their
budget. Remove repeated content and history before increasing an allowance.
Use the `dvd-p4-docs` skill for cleanup passes when it is available.

## Checks

Use targeted checks by default, including at final handoff. Choose tests,
lint, and build checks for the affected code and its direct consumers.
Run the listed full checks only for broad changes or when Emilio asks.
Repeat checks only when later changes invalidate results or a failure
needs investigation.

Root:

```sh
cargo fmt --all -- --check
cargo test --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```

Fuzz (host-only), from `fuzz/`:

```sh
cargo check --all-targets --locked
```

Run ESP commands from `platform/esp32p4`.
