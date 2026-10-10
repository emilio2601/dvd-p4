# Synthetic caption fixtures

`tools/menus/caption-fixtures.py` generates these files with Python 3.10
or later. Run `python3 tools/menus/caption-fixtures.py --check` from the
repository root. The generator imports no production code or tables.

Inputs are the McPoodle theneitherworld caption-wrapper table (access
2026-10-09) and H.262 (02/2000), second edition, §§6.2.2.6, 6.2.3,
6.3.10, 6.3.12, and 7.12. See `docs/DVD_NAVIGATION.md` for source lineage
and the disagreement with the Geocities copy.

Wrapper files use literal attributes and field words. `maximum.bin` has
63 entries. `single.bin` has one extra field without a pair. `reverse.bin`
starts with field 2. `extra.bin` has an odd entry count and identical tags.
`ordinary.bin` has alternating tags.

`telecine.m2v` contains GOP, picture, and picture-coding headers. It has no
decodable picture payload. The first GOP has coded order 0, 3, 1, 2 and
display cadence 3, 2, 3, 2 fields. Its captions use ten literal field words.
The second GOP has two pictures and five field words. All caption words
are self-authored. `positions.txt` records constructed picture-header
positions. It is not output from a production parser or decoder.
