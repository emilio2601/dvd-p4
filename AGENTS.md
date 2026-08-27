# Agent instructions

Read `docs/PROVENANCE.md` before media-format, codec, filesystem, or DVD work.

## Rules

- Do not inspect or copy source from existing DVD, player, or codec projects.
- Use existing executables only as black-box oracles; record version, command,
  input digest, and outcome.
- Derive code and tables from permitted specifications; cite document, edition,
  and clause in the relevant design note.
- Never commit restricted standards, commercial media, or decoded derivatives.
- Keep codec and media crates `no_std`; platform crates own I/O, threads, clocks,
  logging, and allocation policy.
- Keep portable scalar codec kernels as correctness references. Preserve clean
  kernel boundaries for future platform-specific SIMD/DSP implementations,
  validate optimized paths against the reference, and isolate architecture-
  specific or unsafe code.
- Keep independent fixtures independent of production tables and algorithms.
- Give agents non-overlapping ownership; serialize shared API and decode-path edits.
- Preserve unrelated user changes and avoid broad rewrites.
- Use Conventional Commit subjects: `<type>(<scope>): <imperative summary>` for
  scoped changes and `<type>: <imperative summary>` for repository-wide changes.
  Keep subjects at most 72 characters. Use established types such as `feat`,
  `fix`, `test`, `docs`, `refactor`, `perf`, `build`, `ci`, and `chore`. Add a
  body only for non-obvious decisions, constraints, pins, provenance, or
  limitations; explain why and consequences instead of restating the diff.
- Record manual checks not covered by CI with a `Test:` trailer.

## Checks

From the repository root:

```sh
cargo fmt --all -- --check
cargo test --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```

The host-only fuzz package is a separate workspace. Compile its targets from
`fuzz/` without starting a campaign:

```sh
cargo check --all-targets --locked
```

Run ESP commands from `platform/esp32p4` so its toolchain and target apply.
