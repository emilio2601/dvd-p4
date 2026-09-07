# Source provenance policy

## Project statement

Our source is independently written from published specifications, publicly
documented format descriptions, and observed behavior. Existing implementations
are used only as behavioral references/oracles, not copied.

This is a development rule and provenance description, not a legal or
"clean-room" certification.

## Allowed implementation inputs

- Published standards and authorized specification material.
- Public format documentation, errata, conformance descriptions, and authoring
  documentation.
- Streams generated specifically for this project.
- Observed input/output or navigation behavior from existing tools and players.
- Our own design notes, tests, tables, algorithms, and code.

## Prohibited inputs

Do not copy or adapt implementation code from FFmpeg, libmpeg2, libdvdread,
libdvdnav, VLC, OxideAV, or other codec/DVD/player implementations. Do not use an
LLM to translate, rewrite, summarize into code, or structurally imitate such
source. Do not copy implementation comments, table layouts, error recovery, or
test code from them.

Reference software supplied with a standard is still implementation source. Use
its executable output as an oracle unless the project explicitly reviews and
records a different provenance decision before source inspection.

## Required records

Every format module should cite specification document, edition, and clauses in
its design notes. Test manifests tag manual and tool-generated sources so each
source kind requires only its applicable provenance fields. Independent frame
hashes, decoder regression digests, parser traces, typed errors, and black-box
oracle comparisons remain distinct, composable evidence facets.

Do not check restricted standards, commercial disc material, or ISO electronic
inserts into the repository. Do not copy substantial specification prose or
tables into documentation; record concise implementation notes and clause links.

## DVD-Video milestone records

`docs/DVD_VIDEO_MVP.md` is the scope record for the first disc-to-HDMI vertical
slice. Before implementing each new format boundary, its design note must name
the authorized specification, edition, and exact clauses used for field syntax,
address origins, constraints, and error handling. This applies independently to
MMC, USB bulk-only transport, UDF, IFO/navigation data, MPEG program streams,
and DVD LPCM.

Self-authored discs and images require a fixture manifest containing source
asset digests, authoring and image-builder executable versions, complete
commands, output image digest, and observed result. Authoring, burning, and
playback executables remain black boxes. A mountable filesystem or successful
third-party playback is test evidence, not a substitute for the applicable
specification clauses.

## Oracle discipline

Oracle output is evidence, not implementation guidance. Prefer two independent
oracles for surprising behavior. Preserve mismatches as small test cases, then
resolve them from specifications and reasoning. Never inspect an oracle's source
to settle an implementation question.
