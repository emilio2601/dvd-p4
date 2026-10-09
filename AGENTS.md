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

## Checks

Use focused checks during iteration. Run the listed full checks once at
final handoff for code changes. Repeat only when later changes invalidate
results or a failure needs investigation.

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
