# DVD time search

A local seek starts a decoder epoch at a safe GOP. Host and P4 use the same
planner with separate sector I/O and scan storage. Live playback decodes
from about ten seconds before the target with empty overlay state. Exact
decode restores selected subpictures from the route prefix and starts at
title beginning when captions are declared or found. Caption flags are
bits 7 and 6 of VTS video-attribute byte `0x201`.

## Sources and time map

The [DVD-Book exception](PROVENANCE.md) applies to the unavailable DVD
Specifications for Read-Only Disc, Part 3: Video Specifications, Version
1.14.
The SourceForge DVD-Video Information pages (no revision, accessed
2026-09-23) describe the [IFO header](https://dvd.sourceforge.net/dvdinfo/ifo.html)
(`0xD4` VTS time-map pointer, `0x200` video attributes),
[VTS_TMAPTI](https://dvd.sourceforge.net/dvdinfo/ifo_vts.html),
[PCI_GI](https://dvd.sourceforge.net/dvdinfo/pci_pkt.html), and
[DSI_GI](https://dvd.sourceforge.net/dvdinfo/dsi_pkt.html). A self-authored
V1 ISO checks pointer and NAV address origins.

`VTS_TMAPTI` has one map per PGC, with a time unit and title-VOB sectors;
bit 31 marks NAV time-code discontinuity. The parser checks bounds, PGC
references, counts, and address order. A zero pointer, empty map, or bad
map leaves title playback active. A map applies when the route starts at
PGC cell 1 and estimated read is at most 6,500 sectors. The planner picks
an entry at least one interval before target minus two seconds, validates
it and the first/final NAV sectors, then reads forward.

## Search and restart

Without a usable map, binary probes seek an earlier NAV. Each reads at most
512 sectors inside a selected cell and checks NAV, VOB, cell, VOBU end, and
time. Failure uses the complete index. From a NAV the planner scans to the
target for a sequence header and valid first GOP in one VOBU. An open GOP
drops leading B pictures lacking a reference. The anchor should be at least
one second early. Fallback windows are four, eight, and sixteen seconds,
then the complete index. Targets stay between first NAV start and final NAV
end minus 100 ms.

A forward seek estimates distance from retained NAV and time-map rate. It
reads at most 6,500 sectors. Five P4 measurements at three positions on one
drive and DVD set this cost limit. The host caches at most 64 MiB of read
sectors. P4 stores NAV in PSRAM and rereads from about two seconds early.

Exact seek scans the route prefix for complete selected subpictures.
Captions, an incomplete unit at anchor, or a failed scan use the complete
index. Live playback starts with fresh decoder state.

`tools/dvd/make-no-time-map-iso.py` clears the time-map pointer in each IFO
and BUP of a self-authored ISO; `--one-chapter` keeps cells and VOB bytes.
Keep the generated ISO outside Git. Ignored tests use `DVDP4_NO_TMAP_ISO`
for one-hour and later ten-second seeks, compare linear output, restore a
pre-anchor subtitle, and require fewer than 400 decoded frames for the
one-hour live seek.
