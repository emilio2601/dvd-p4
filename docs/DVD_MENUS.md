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
- https://dvd.sourceforge.net/dvdinfo/uops.html, user-operation masks.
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
Menu and subpicture presentation requires a 720x480 or 720x576 picture.
Reduced-width and half-height overlay coordinate conversion is not implemented.

## Recorded source disagreement

The substitute PGC header table lists still time at 0xA2 and playback mode at
0xA3. The generated menu disc from dvdauthor 0.7.2 stores `pause="inf"` as
0xFF at 0xA3; its looping menu stores zero there. Both store zero at 0xA2.
The parser uses playback mode at 0xA2 and still time at 0xA3. This correction
is based on authoring output, not implementation source. Synthetic metadata
tests and the generated-disc check retain the distinction. The local generator
manifest records exact commands, binary versions and digests, and input hashes.

## Supported local route

`play-disc IMAGE.iso` starts at first-play. `play-dvd` retains direct title
selection. Arrow keys follow the authored button links. Enter activates the
selected button. Mouse input uses physical window coordinates. M calls the
root menu and saves the title position. Escape closes the player.

The command core supports types 0-3: NOP, Goto, Break, Exit, title jumps,
menu jumps/calls, PGC/program/cell/chapter links, resume, stream selection,
highlight selection, register moves, arithmetic, and comparisons. Swap,
random, counter mode, navigation timers, parental operations, and combined
instruction types 4-6 are rejected. Each table has a 1,024-instruction budget.
The platform limits command-only navigation to 128 transitions. A command
error includes the current domain and command bytes. Failed commands do not
publish partial register changes.

The initial host route supports sequential cells, menu and title domains,
AC-3 or stereo LPCM, silent menus, PGC and cell stills, and menu loops. It
resolves the English menu language or the first authored language. The IFO
video size and aspect must agree with the MPEG sequence. Each playback
transition cancels old decoding and resets the presentation epoch. M/resume
uses title-entry decoding and discards media before the saved timestamp.

The NAV parser checks sector, VOB, and cell identities against the IFO route.
It selects the native button group. Legacy letterbox/pan-and-scan groups and
nonzero button start numbers are rejected. Highlight retention, command
replacement, forced selection, and forced activation use the presentation
clock. User menu calls and button input obey their PGC/NAV operation masks.
Window close remains available. NAV highlight timestamps are compared on the
current route timeline; timestamp wrap is not implemented for highlights.

Subpicture assembly is limited to 53,220 bytes. The decoder supports the
four-colour run syntax, display start/stop, palette and alpha changes, display
area, and field offsets. The optional regional colour-change command (07)
is rejected. Control sequences have a 256-block budget. The platform owns
bitmap and RGBA buffers. The GPU applies the same transform to video and DVD
overlays. Playback notices remain in window coordinates.

A silent route uses a host clock anchored to its first picture PTS. A route
with audio uses the audio device clock. A still holds the final picture and
keeps button input active. Finite stills use a host deadline after media drains.
Motion menus execute their post commands after the final picture duration.

The metadata cache is limited to 32 MiB. The decode channel holds 16 events;
the window holds at most 32 pictures and 64 queued NAV/SPU events of each kind.
This route does not implement multi-angle playback, seamless branching,
copy protection, general subtitle controls, or P4 menu integration. It is a
bounded menu subset, not a claim of compatibility with every authored disc.
