# Local DVD menus

## Format sources

DVD Specifications for Read-Only Disc, Part 3: Video Specifications is
unavailable. The exception in `PROVENANCE.md` applies. No player, codec,
filesystem, or authoring implementation source is used.

The substitute is the DVD-Video Information site, maintained by the
SourceForge dvd project, no numbered revision, accessed 2026-09-18:

- https://dvd.sourceforge.net/dvdinfo/ifo.html, Video Attributes and IFO headers.
- https://dvd.sourceforge.net/dvdinfo/ifo_vmg.html, VMGM_PGCI_UT.
- https://dvd.sourceforge.net/dvdinfo/ifo_vts.html, VTSM_PGCI_UT.
- https://dvd.sourceforge.net/dvdinfo/pgc.html, header, commands, maps, cells.
- https://dvd.sourceforge.net/dvdinfo/vmi.html, instruction types and operands.
- https://dvd.sourceforge.net/dvdinfo/sprm.html, system registers.
- https://dvd.sourceforge.net/dvdinfo/pci_pkt.html, PCI_GI, HLI_GI, SL_COLI, BTN_IT.
- https://dvd.sourceforge.net/dvdinfo/dsi_pkt.html, DSI_GI and VOBU_SRI.
- https://dvd.sourceforge.net/dvdinfo/spu.html, SPUH, pixel runs, control sequences.

All IFO addresses use the origin stated by their table. End addresses are
inclusive. First-play uses a byte address; menu table pointers use sectors.
Cell sectors are relative to the selected menu VOB or title VOB set.
Menu language units contain bounded PGC tables. Command-only PGCs have no
program or cell tables. Commands remain eight-byte values at the IFO boundary.

The subpicture source calls its words "small endian" but says the least
significant byte is last. This implementation uses big-endian values, checked
against independently authored streams. Subpicture coordinates have inclusive
endpoints. Bitmap output and button bounds use DVD picture coordinates.

## Design

IFO and menu cores use `no_std`. The platform owns storage, buffers, clocks,
audio, rendering, and input. Navigation emits actions. It does not perform I/O.
A command budget rejects cycles that do not reach playback or a wait state.
Unknown commands and unsupported navigation modes fail with a trace.

Native 4:3 and 16:9 presentation fit inside the window. Window resize does not
change the authored presentation mode. One viewport transform positions video,
overlays, and button bounds. Its inverse rejects points in the black bars.
Legacy letterbox and pan-and-scan presentations are outside the initial route.

## Recorded source disagreement

The substitute PGC header table lists still time at 0xA2 and playback mode at
0xA3. The generated menu disc from dvdauthor 0.7.2 stores `pause="inf"` as
0xFF at 0xA3; its looping menu stores zero there. Both store zero at 0xA2.
The parser uses playback mode at 0xA2 and still time at 0xA3. This correction
is based on authoring output, not implementation source. Synthetic metadata
tests and the generated-disc check retain the distinction. The local generator
manifest records exact commands, binary versions and digests, and input hashes.
