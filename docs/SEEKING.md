# DVD time search

A seek starts an epoch at a safe GOP. Host and P4 share the planner with
separate I/O and scan storage. Live playback starts about ten seconds early
with empty overlays. Exact decode restores selected subpictures from the
route prefix and starts at title beginning for declared or found captions.
Caption flags are bits 7/6 of VTS video-attribute byte `0x201`.

For a fixed angle, time probes ignore NAV packets from other angle cells.
The planner resolves selected spans within the local restart window before
the seek scan, with at most 8,192 spans. Exact subtitle history and the
fallback index can require a full prefix or route scan. Playback and pre-roll resolve one unit at a time.
The audio-end scan parses only selected VOBUs. Its byte offsets count the
physical cell ranges, including other-angle gaps and repeated cells.
See [angle syntax, cache, and limits](DVD_NAVIGATION.md). Live angle changes are
unsupported. P4 navigation routes retain their existing menu and resume
controls; user time-seek controls for those routes remain unsupported.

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
references, counts, and address order. Zero pointers and empty/bad maps keep playback active. A map applies when the route starts at
PGC cell 1 and estimated read is at most 6,500 sectors. The planner picks
an entry at least one interval before target minus two seconds, validates
it and the first/final NAV sectors, then reads forward.

## Search and restart

Binary probes find an earlier NAV when the map is unusable. Each reads at
most 512 sectors in a selected cell and checks NAV, VOB, cell, VOBU end,
and time; failure uses the complete index. A forward scan finds a sequence
header and valid first GOP in one VOBU. Open GOPs drop leading B pictures
with missing references. Anchors should be at least one second early.
Fallback windows are four, eight, and sixteen seconds, then the complete
index. Targets span first NAV start to final NAV end minus 100 ms.

Forward seek estimates distance from retained NAV and time-map rate and
reads at most 6,500 sectors. Five P4 measurements at three positions on one
drive/DVD set this limit. Host read cache holds 64 MiB; P4 stores NAV in
PSRAM and rereads from about two seconds early.

Exact seek scans the route prefix for complete selected subpictures.
Captions, an incomplete unit at anchor, or a failed scan use the complete
index.
`tools/dvd/make-no-time-map-iso.py` clears the time-map pointer in each IFO
and BUP of a self-authored ISO; `--one-chapter` keeps cells and VOB bytes.
Keep the generated ISO outside Git. Ignored tests use `DVDP4_NO_TMAP_ISO`
for one-hour and later ten-second seeks, compare linear output, restore a
pre-anchor subtitle, and require fewer than 400 decoded frames for the
one-hour live seek.
