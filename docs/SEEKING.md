# DVD time search

A seek finds the sector where MPEG-2 decoding can restart.
Host and P4 use the same planner. A new epoch discards queued output from
before the seek. Live playback starts decoding about ten seconds early with
empty overlays, drops early pictures, and trims PCM to the target sample.
Exact decode also restores subtitle and caption state. The P4 accepts time
seeks on linear routes and supports menus and resume on first-play routes.

## Host clock segments

When a cell sets the STC discontinuity flag (`0x0200`) on a continuous
AC-3 or silent route, the host drains reordered pictures. It aligns the new
cell's NAV start with the previous cell's NAV end on the output clock. The resulting offset applies
to video, audio, subpictures, and highlights.

If the old segment ends at output PTS 180,000 and the next cell starts at
disc PTS 7,606, the offset is 172,394 ticks at 90 kHz. Seeking to output
PTS 200,000 then means searching for disc PTS 27,606 in that segment.
The host selects the segment from its boundary NAV packs and builds the
seek index in native time. It adds the offset back to the seek result and
cached subtitle PTS. For menu resume and subtitle changes it also restores
the navigation cell from the segment's first sector.

## Locating a restart point

The PGC time map (`VTS_TMAPTI`) gives title-VOB sectors at fixed intervals.
Entry bit 31 marks a NAV time-code discontinuity. The parser checks bounds,
PGC references, counts, and address order.

1. For a route starting at PGC cell 1 in the initial segment, try a map
   entry at least one interval before the target minus two seconds. Validate
   the candidate and the first/final NAV sectors. Allow up to 6,500 sectors
   of estimated reads.
2. For a missing or unusable map, probe up to 512 sectors per binary-search
   step. Check the selected cell, VOB and cell IDs, VOBU end, and time.
   Failed probes fall back to the complete index.
3. Scan forward for a sequence header and valid first GOP in one VOBU.
   Open GOPs drop leading B pictures with missing references. Aim at least
   one second before the target. Fallback windows are four, eight, and
   sixteen seconds, then the complete index.

Targets span first NAV start to final NAV end minus 100 ms. Forward
seeks use the retained NAV and time-map rate with the same 6,500-sector
limit. The host caches 64 MiB of reads. The P4 keeps NAV records in PSRAM
and rereads from about two seconds before the target.

Fixed-angle probes use only the selected cells, with at most 8,192 spans
in the restart window. Playback and pre-roll resolve one unit at a time.
The audio-end scan reads selected VOBUs. Its offsets include sectors
occupied by other angles and repeated cells. See [angle handling](DVD_NAVIGATION.md#angles-stills-and-storage).

## Exact seek and verification

Exact seek scans the route prefix for complete selected subpictures. An
incomplete unit at the anchor or a failed scan requires the complete
index. Declared captions (VTS video-attribute byte `0x201`, bits 7/6) or
captions found in the stream require decoding from title start.

`tools/dvd/make-no-time-map-iso.py` clears the time-map pointer in each IFO
and BUP of a self-authored ISO. `--one-chapter` keeps cells and VOB bytes.
Keep the ISO outside Git. The `DVDP4_NO_TMAP_ISO` tests compare one-hour
and later ten-second seeks with linear decode, restore a pre-anchor subtitle,
and require fewer than 400 decoded frames for the one-hour live seek.

## Format sources

The [DVD-Book exception](PROVENANCE.md#dvd-book-exception) applies to
*DVD Specifications for Read-Only Disc, Part 3: Video Specifications*,
Version 1.14. SourceForge DVD-Video Information (no revision, accessed
2026-09-23) documents the [IFO header](https://dvd.sourceforge.net/dvdinfo/ifo.html)
(`0xD4` VTS time-map pointer and `0x200` video attributes),
[VTS_TMAPTI](https://dvd.sourceforge.net/dvdinfo/ifo_vts.html),
[PCI_GI](https://dvd.sourceforge.net/dvdinfo/pci_pkt.html), and
[DSI_GI](https://dvd.sourceforge.net/dvdinfo/dsi_pkt.html). A self-authored V1 ISO checks pointer and sector origins.
