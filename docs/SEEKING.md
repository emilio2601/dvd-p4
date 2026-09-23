# DVD time search

The DVD Specifications for Read-Only Disc, Part 3: Video Specifications,
Version 1.14 is unavailable. This design uses the DVD-Book exception in
`docs/PROVENANCE.md`. Field sources are the SourceForge DVD-Video Information
pages, no numbered revision, accessed 2026-09-23: [IFO header](https://dvd.sourceforge.net/dvdinfo/ifo.html),
VTS time-map pointer at `0xD4` and VTS video attributes at `0x200`;
[VTS tables](https://dvd.sourceforge.net/dvdinfo/ifo_vts.html), section
`VTS_TMAPTI`; [PCI](https://dvd.sourceforge.net/dvdinfo/pci_pkt.html),
section `PCI_GI`; and [DSI](https://dvd.sourceforge.net/dvdinfo/dsi_pkt.html),
section `DSI_GI`. These pages have one maintainer. The self-authored V1 ISO
checks the pointer and NAV address origins. A zero pointer in the derived ISO
means that the time map is absent. `VTS_TMAPTI` has one map for each PGC. A
map has a time unit, an entry count, and title-VOB sector addresses. Bit 31
marks a NAV time-code discontinuity. The parser checks table bounds, PGC
references, counts, and increasing sector addresses. It removes bit 31 from
each address. An empty or absent map supplies no seek hint. A malformed map
does not prevent title playback; seeking uses NAV binary search instead.

The host uses a local seek when the selected route has no subtitle stream and
the VTS video attributes do not declare line-21 captions. Linear `play <ISO>`
does not select a subtitle stream, so it uses the same local path when the IFO
does not declare captions. The two caption flags
are bits 7 and 6 of byte `0x201`. This check assumes that the IFO describes
the stream correctly. A local scan also rejects caption packets if it finds
them. A selected subtitle stream or declared captions requires the complete
route index to restore state.

The local path uses an IFO time-map entry when the selected route starts at
PGC cell 1 and the estimated map-to-target read is within 6,500 sectors.
It chooses an entry at least one map interval before the target minus two
seconds. It reads and checks the mapped NAV sector and the first and final
NAV sectors. It reads forward only if the mapped NAV time precedes the
target. If a map is absent, invalid, outside the route, or too expensive,
the path uses sector binary search. Each binary
probe reads forward by at most 512 sectors to find a NAV sector. A probe
cannot cross a selected cell without using that cell's address range. It
checks each NAV sector, VOB ID, cell ID, VOBU end sector, and time range
against the selected route. A failed probe uses the complete route index.
From the earlier NAV, the host reads forward to the target NAV. It retains
the sectors for the GOP scan. If it finds no restart point, it starts again
from NAV points at four, eight, and sixteen seconds before the target. The
sector cache prevents a second read of the old window.
The GOP scan uses the retained sectors, but parses them again. It requires a
sequence header and a valid first GOP header in one VOBU. The GOP can be open.
The decoder drops leading B pictures of an open GOP if the older reference is
absent after restart. It decodes the I picture and later pictures. The scanner
chooses an anchor at least one second before the target. If no safe anchor
exists, it uses the complete route index. The target
is clamped to the first NAV start and the final NAV end minus 100 ms.

After a bounded seek, the host and P4 retain the target NAV point and a local
sector-rate estimate. A later forward seek uses that rate, and the time-map
rate when available, to estimate the sector distance. It reads forward when
the estimate is at most 6,500 sectors. The reader also stops after 6,500
sectors if the estimate is wrong, then uses a map or binary search. The
6,500-sector value is from five repeated P4 measurements at three positions
on one DVD and drive. It is a starting cost value, not a DVD limit.

The host retains forward-read sectors in memory for the GOP scan. Its cache
uses at most 64 MiB. The P4 does not retain that sector buffer. During a
forward search, it records the NAV point about two seconds before the target.
It rereads only that short window for the GOP scan. If no safe anchor exists,
both paths widen the window to four, eight, and sixteen seconds. A selected
subtitle or declared caption stream still uses the complete route index to
restore state.

This path does not retain a decoder state across a seek. A ten-second jump
still starts a new decoder epoch, but it reads only a local window before
restart on a route without selected subtitles or declared captions. Other
routes retain the complete scanner. A future decoder-state handoff can remove
the restart for short forward jumps.

The test generator `tools/dvd/make-no-time-map-iso.py` clones a self-authored
ISO and clears the VTS time-map pointer in each IFO and BUP. Its
`--one-chapter` option exposes one chapter and one program while retaining all
cells and VOB bytes. The generated ISO stays outside the repository. The
ignored host test uses `DVDP4_NO_TMAP_ISO`, searches 60 minutes into that
fixture, then searches 10 seconds forward. A second ignored test compares
bounded seeking with linear video and PCM output in its first cell.
