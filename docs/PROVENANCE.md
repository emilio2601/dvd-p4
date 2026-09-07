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
- For syntax specified only in unavailable proprietary DVD Books, public
  unofficial or reverse-engineered format documentation, subject to the
  DVD-Book exception below.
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
the specification, edition, and exact clauses used for field syntax, address
origins, constraints, and error handling when that material is available to the
project. This applies independently to MMC, USB bulk-only transport, UDF,
IFO/navigation data, MPEG program streams, and DVD LPCM.

### DVD-Book exception

The DVD Forum application-format books, including **DVD Specifications for
Read-Only Disc, Part 3: Video Specifications**, are not expected to be available
to the project. For behavior whose controlling definition exists only in those
books, implementation may instead be derived from publicly accessible,
unofficial or reverse-engineered format documentation. This exception covers
DVD-Video container, navigation, subpicture, and private-stream syntax; it does
not relax the prohibition on inspecting or adapting player, filesystem, codec,
or authoring implementation source.

The relevant design note must identify the unavailable DVD Book and record each
substitute source's title, author or maintainer when known, revision or access
date, URL, and section used. It must distinguish corroborated facts from
inferences, record material disagreements or unknowns, and describe the chosen
strict rejection behavior. Prefer agreement between independent descriptions
and check surprising behavior with independently constructed streams or
black-box oracles. Lack of a DVD Book clause number alone is not a provenance
block under this exception.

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
