# Source provenance policy

Source derives from published specifications, public format documents,
and observed behavior. DVD, player, and codec implementation source is prohibited.

## Allowed inputs

- Published standards and authorized specification material.
- Public format, errata, conformance, and authoring documentation.
- Public unofficial documentation for syntax only unavailable DVD Books define.
- Streams generated for this project.
- Observed input, output, or navigation behavior of existing tools and players.
- Project design notes, tests, tables, algorithms, and code.

## Prohibited inputs

- Prohibited: code, comments, table layouts, recovery, or tests from FFmpeg,
  libmpeg2, libdvdread, libdvdnav, VLC, OxideAV, or other codec/DVD/player
  implementations, including LLM translations, rewrites, or imitations.
- A standard's reference software is implementation source. Use its output
  as an oracle; inspection requires a recorded provenance decision.

## Required records

- Each format module cites specification, edition, and clauses in its design
  note: `docs/MPEG2.md`, `docs/AUDIO_FORMATS.md`,
  `docs/DVD_NAVIGATION.md`, and `docs/COMPANION.md`.
- Fixture catalogs or manifests identify manual and tool-generated sources.
- Records identify implementation sources and reproducible fixture generators.
  Generated fixtures name generator, required tool versions, and command.
  Automated checks must verify stored digests. Prose and manual test records
  use artifact names, commands, and outcomes instead of hashes.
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

### CSS documentation exception

Content Scramble System (CSS) algorithms have an exception for input
documents. Permitted references are David S. Touretzky,
[*The CSS Decryption Algorithm*, Version 2.1 (2000-07-09)](https://groups.csail.mit.edu/mac/users/hal/css/css.html);
Frank A. Stevenson,
[*Cryptanalysis of Contents Scrambling System* (1999-11-08, updated 1999-11-13)](https://www.cs.cmu.edu/~dst/DeCSS/FrankStevenson/analysis.html);
helo2804,
[*Content Scramble System – A Study*](https://github.com/helo2804/css_study);
and Wikipedia,
[*Content Scramble System*](https://en.wikipedia.org/wiki/Content_Scramble_System).
This exception permits independent code and table derivation from the
documented methods, formulas, and algorithms, even when a document derives
from implementation source. Record the document revision or access date,
sections used, and source lineage in the CSS design note. Agent summaries
keep this lineage. Do not inspect or copy implementation source, embedded
code, or tests. Do not use line-by-line code translations. Document reuse
must follow its license. All other provenance and oracle rules apply.

## DVD-Video records

- Before implementation, the format design note names specification, edition,
  and available exact clauses for syntax, address origins, constraints, and
  errors. This covers MMC, UDF, IFO/navigation, MPEG program streams, DVD LPCM.

### DVD-Book exception

- DVD Forum books, including DVD Specifications for Read-Only Disc, Part 3:
  Video Specifications, are unavailable. For behavior only they define, use
  public unofficial or reverse-engineered documentation.
- Covers DVD-Video container, navigation, subpicture, private-stream syntax.
  Player, filesystem, codec, and authoring implementation source stays prohibited.
- Name the unavailable Book and each substitute's title, author/maintainer,
  revision/access date, URL, section used.
- Distinguish confirmed facts and inferences; record disagreements, unknowns,
  and chosen rejection behavior.
- Prefer agreement between independent descriptions. Check surprising behavior
  with independently built streams or black-box oracles.
- The exception permits unavailable Book clause numbers.
- Self-authored discs require a checked-in generator or documented reproducible
  command. Hardware checks record fixture, hardware, command, outcome.
- Authoring, burning, and playback executables are black boxes. Mounting and
  third-party playback provide test evidence.

## Oracle discipline

- Oracle output provides test evidence; specifications guide implementation.
- Prefer two independent oracles for surprising behavior.
- Keep small mismatch tests; resolve them from specifications.
- Oracle source inspection is prohibited for implementation questions.
