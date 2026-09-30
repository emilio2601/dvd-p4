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

The host and P4 use a local seek to restart video. The two line-21 caption flags
are bits 7 and 6 of byte `0x201` in the VTS video attributes. An exact
decode rejects a local restart when the IFO declares captions or a local
scan finds caption packets. It then starts at the title start to restore
caption memory. Live playback on both platforms permits a local restart with empty caption
memory. It decodes from about ten seconds before the requested time. New
caption commands can then fill the memory. A caption that began before the
restart can be absent until the next caption command. The IFO check assumes
that the IFO describes the stream correctly.

The local path uses an IFO time-map entry when the selected route starts at
PGC cell 1 and the estimated map-to-target read is within 6,500 sectors.
The shared local planner chooses the recent NAV point, the time-map hint, or
binary search. It also chooses the two-, four-, eight-, and sixteen-second
GOP scan windows. Host and P4 provide sector reads, scan storage, and
cancellation to this planner. The same decision order applies to both.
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
exists, it uses the complete route index. The target is clamped to the first
NAV start and the final NAV end minus 100 ms.

An exact seek with a selected subtitle stream scans the route prefix through
the anchor VOBU. It restores complete selected subpictures before the anchor.
The prefix scan checks that no selected subpicture unit crosses the anchor.
If the prefix contains captions, has an incomplete subpicture at the anchor,
or cannot be scanned, the host uses the complete route index. The prefix
scan cost grows with the target time. Live playback does not do this prefix
scan. It starts subtitle state empty and reads subpictures during the short
decode before the requested time. A subpicture from before the restart can be
absent until the next subpicture arrives.

After a local seek, the host and P4 retain the target NAV point and a local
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
both paths widen the window to four, eight, and sixteen seconds. Both use the
same ten-second live pre-roll rule. The host retains read sectors in memory.
The P4 uses PSRAM for its scan records and rereads the short window.

This path does not retain decoder state across a seek. A ten-second jump
starts a new decoder epoch. Live playback uses a short decode before the
requested time for subtitles and captions. Exact decoding keeps the route
prefix scan for selected subtitles and the complete scan for captions. A
future decoder-state handoff can remove the restart for short forward jumps.

The test generator `tools/dvd/make-no-time-map-iso.py` clones a self-authored
ISO and clears the VTS time-map pointer in each IFO and BUP. Its
`--one-chapter` option exposes one chapter and one program while retaining all
cells and VOB bytes. The generated ISO stays outside the repository. The
ignored host test uses `DVDP4_NO_TMAP_ISO`, searches 60 minutes into that
fixture, then searches 10 seconds forward. A second ignored test compares
local seeking with linear video and PCM output in its first cell. An authored
ISO test checks that an exact local seek restores a subtitle that starts
before the video restart point. A live seek test at one hour checks that the
host does not read the subtitle prefix and decodes fewer than 400 video
frames before the requested time.
