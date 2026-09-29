# Source provenance policy

Source is written from published specifications, public format documentation,
and observed behavior. No existing DVD, player, or codec source was inspected.

## Allowed inputs

- Published standards and authorized specification material.
- Public format, errata, conformance, and authoring documentation.
- Public unofficial documentation for syntax only unavailable DVD Books define.
- Streams generated for this project.
- Observed input, output, or navigation behavior of existing tools and players.
- Project design notes, tests, tables, algorithms, and code.

## Prohibited inputs

- Do not copy or adapt code, comments, table layouts, error recovery, or tests
  from FFmpeg, libmpeg2, libdvdread, libdvdnav, VLC, OxideAV, or other codec,
  DVD, or player implementations.
- Do not use an LLM to translate, rewrite, or imitate such source.
- Reference software shipped with a standard is implementation source. Use its
  output as an oracle. Inspect it only after a recorded provenance decision.

## Required records

- Each format module cites specification, edition, and clauses in its design
  note: `docs/MPEG2.md`, `docs/AUDIO_FORMATS.md`,
  `docs/DVD_NAVIGATION.md`, and `docs/COMPANION.md`.
- Test manifests tag manual and tool-generated sources. Each kind needs only
  its applicable provenance fields.
- Keep provenance records that identify implementation sources and reproducible
  fixture generators. A generated fixture records its generator, required tool
  versions, and command. Store a digest only when an automated check verifies
  it. Do not store artifact hashes in prose or manual test records.
- Do not commit restricted standards, commercial discs, or ISO inserts.
- Do not copy substantial specification prose or tables. Record concise notes
  and clause links.

### DTS codebook exception

`crates/dts/src/vq_tables.rs` has an input-source and implementation-table
exception for the numeric values in `ADPCM_PREDICTOR_COEFFICIENTS_Q13` and
`HIGH_FREQUENCY_VQ_SAMPLES`. The exception waives source and derivation
records for these values. Codec code, comments, algorithms, tests, and other
tables follow the standard policy above.

The Rust types fix the array sizes and value bounds. A unit test checks the
published example in ETSI TS 102 114 V1.4.1, D.10.1.

## DVD-Video records

- Before you implement a format boundary, its design note names specification,
  edition, and exact clauses for field syntax, address origins, constraints,
  and error handling, when the project has that material.
- This applies to MMC, USB bulk-only transport, UDF, IFO/navigation data,
  MPEG program streams, and DVD LPCM.

### DVD-Book exception

- DVD Forum books, including DVD Specifications for Read-Only Disc, Part 3:
  Video Specifications, are unavailable. For behavior only they define, use
  public unofficial or reverse-engineered documentation.
- Covers DVD-Video container, navigation, subpicture, and private-stream
  syntax. The ban on player, filesystem, codec, or authoring source holds.
- Name the unavailable Book. Record each substitute's title, author or
  maintainer, revision or access date, URL, and section used.
- Separate corroborated facts from inferences. Record disagreements and
  unknowns. Describe the rejection behavior chosen.
- Prefer agreement between independent descriptions. Check surprising behavior
  with independently built streams or black-box oracles.
- A missing Book clause number alone does not block provenance.
- A self-authored disc must come from a checked-in generator or a documented
  reproducible command. A manual hardware check records the fixture, hardware,
  command, and outcome.
- Authoring, burning, and playback executables are black boxes. A mountable
  filesystem or third-party playback is test evidence only.

## Oracle discipline

- Oracle output is evidence, not implementation guidance.
- Prefer two independent oracles for surprising behavior.
- Keep mismatches as small test cases. Resolve them from specifications.
- Do not inspect an oracle's source to settle an implementation question.
