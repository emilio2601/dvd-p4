# Synthetic angle NAV fixture

`angle1.bin` contains 28 synthetic sectors. It contains no video or audio.
The DSI fields use DVDInfo, *DSI Packet Layout*, DSI_GI and SML_PBI,
access 2026-10-09. The unavailable specification is DVD Book, Part 3: Video.

The generator is `tools/menus/angle-fixtures.py`. It uses literal field
values. It does not import production code, tables, or routing algorithms.
It requires Python 3.10 or later. Run from the repository root:

```sh
python3 tools/menus/angle-fixtures.py
python3 tools/menus/angle-fixtures.py --check
```

Angle 1 has VOB id 2. Its sector ranges are 10–13, 20–21, and 24–25,
inclusive. NAV sectors are 10, 12, 20, and 24. VOB ids 3 and 4 are other
angles. The first unit contains two VOBUs. The final unit uses the terminal
pointer. Tests mutate pointers, bounds, flags, and identities in memory.
The final unit starts in cell 1 at sector 24 and ends in cell 2 at sector 27.
Cell 1 ends at sector 25. Cell 2 starts at sector 26 with Unit_End set.
