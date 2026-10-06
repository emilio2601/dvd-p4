# DVD formats and navigation

Portable `udf`, `mpeg-ps`, `dvd-ifo`, `dvd-menu`, and `cea608` read a bounded
DVD-Video subset; platforms own I/O, buffers, clocks, input, and rendering.
The [DVD-Book exception](PROVENANCE.md) applies to DVD Specifications for
Read-Only Disc, Part 3: Video Specifications, Version 1.14.

## Disc and Program Stream

`dvd-p4-udf` mounts one read-only UDF 1.02 volume/partition. Root and
`VIDEO_TS` files use one recorded extent each. `DiscLba` checks partition
start plus `PartitionLbn`. Mount reads LBA 256, bounded Main Volume
Descriptor Sequence, File Set Descriptor, and root/child ICBs. File Entries
use Strategy Type 4 and one short allocation descriptor. Directories hold
at most 32 contiguous blocks; a two-block window reads crossing File
Identifier Descriptors. Checks cover tag checksum/CRC, location, reserved
fields, partition bounds, allocation kind, and arithmetic. The parser
rejects ISO 9660, virtual/sparing/metadata partitions, extended entries,
continuations, symbolic links, and multiple file sets.

UDF sources are [ECMA TR/112 Part 7, UDF 1.02, first edition (2023-12)](https://ecma-international.org/wp-content/uploads/ECMA_TR-112-7_1st_edition_december_2023.pdf),
2.1.1–2.1.4, 2.2.3–2.2.6, 2.3.1, 2.3.2, 2.3.4–2.3.6,
2.3.10.1–2.3.10.2, 6.5, 6.9–6.9.2; and
[ECMA-167, second edition (1994-12)](https://dev.ecma-international.org/wp-content/uploads/ECMA-167_2nd_edition_december_1994.pdf),
Part 3 7.1–7.2, 8.4.2, 10.2, 10.5–10.6 and Part 4 7.1–7.3,
8.5–8.6, 14.1, 14.4, 14.6, 14.9, 14.14. ECMA TR/71, first edition
(1998-02), names the DVD UDF Bridge basis.

`dvd-p4-mpeg-ps` reads MPEG-2 packs, system/packet units, program end, PES
headers, 33-bit PTS/DTS, video IDs, `private_stream_1`, and MPEG audio
IDs `0xc0..=0xdf`. It skips bounded `private_stream_2`, padding, maps, and
directories. Zero PES length and units above 65,541 bytes fail. Arbitrary
input chunks yield borrowed events. `VideoPtsAssociator` binds PES PTS to
picture-start offset across I/P/B reordering. A sequence or GOP header can
open the unit. A second PTS before picture start fails; a full table evicts
its lowest-offset entry and infers that picture's time. Source:
[ITU-T H.222.0 (2014-10)](https://www.itu.int/rec/T-REC-H.222.0-201410-S/en),
2.4.3.6–2.4.3.7 and 2.5.3.1–2.5.3.7.

## IFO sources and direct titles

SourceForge DVD-Video Information (no revision, accessed 2026-09-18): [IFO headers](https://dvd.sourceforge.net/dvdinfo/ifo.html),
[VMG](https://dvd.sourceforge.net/dvdinfo/ifo_vmg.html),
[VTS](https://dvd.sourceforge.net/dvdinfo/ifo_vts.html),
[PGC](https://dvd.sourceforge.net/dvdinfo/pgc.html),
[VM commands](https://dvd.sourceforge.net/dvdinfo/vmi.html),
[registers](https://dvd.sourceforge.net/dvdinfo/sprm.html),
[operation masks](https://dvd.sourceforge.net/dvdinfo/uops.html),
[PCI/HLI](https://dvd.sourceforge.net/dvdinfo/pci_pkt.html),
[DSI/VOBU](https://dvd.sourceforge.net/dvdinfo/dsi_pkt.html), and
[SPU](https://dvd.sourceforge.net/dvdinfo/spu.html). Generated discs check disputed fields and origins; manifests record
commands, versions, verified digests.

`dvd-p4-dvd-ifo` borrows big-endian IFO data. Table sector pointers start
at IFO origin, table byte pointers at table origin, and PGC byte pointers
at PGC origin; ends are inclusive. Program/cell IDs start at 1. `VobSector`
starts at the selected VOB set. UDF resolves the ambiguous VMG title-set
address as `VTS_nn_0.IFO`; IFO/UDF disagreement fails. Checks cover bounds,
overlap, counts, increasing PGC/program maps, and ordered cells. Limits:
99 titles, 99 title sets, 1,024 PGCs, 8 MiB per borrowed IFO.

`LinearTitle` accepts one angle, increasing chapter programs in one PGC,
sequential cells, empty pre/cell command tables, and an empty post table or
one unconditional `Exit` (SourceForge VM Type 1, Direct 1, CMP 0, CMD 1).
Direct routes read ordered cells, including gaps. Proxy limits: 2 MiB per
IFO, 1,024 chapters. Logical audio/subtitle tracks start at 1; PGC controls
map them to physical substreams.
Titles can use silent output or [supported audio](AUDIO_FORMATS.md):
48 kHz AC-3 (at most six channels), DVD LPCM, MPEG-1 Layer II mono/stereo,
or DTS Core with matching IFO count. Video is MPEG-2 stream 0. Subtitles
use two-bit RLE, native-aspect mapping, and the PGC palette. Decoders check
packet formats.

## Menus and commands

`play iso:IMAGE.iso` and `play DRIVE` follow first-play; `--first-play`
requests it explicitly. `--title`, `--chapter`, and `--end-chapter` select
direct entry. [Microsoft DVD Basics](https://learn.microsoft.com/en-us/windows/win32/directshow/dvd-basics)
(accessed 2026-09-29) describes menu/title domains. Host controls are
arrows, pointer, Enter, M root-menu call with title resume, and Escape. A
menu call with no title-set menu keeps playback. The navigator runs
first-play, buttons, stream selection, and menu/title returns. VM types 0–3
include NOP, Goto,
Break, Exit, title/menu jumps and calls, PGC/program/cell/chapter links,
resume, stream/highlight selection, register moves, arithmetic, and
comparisons. It rejects swap, random, counter mode, timers, parental
operations, and combined types 4–6. Each table has a 1,024-instruction
budget; command-only navigation has 128 transitions. On failure, registers
keep their values.

The host selects English or the first disc language and supports sequential
cells, silent menus, stills, and loops. Menu video is 720x480 or 720x576.
A 4:3 or 16:9 viewport transforms video, overlays, and button bounds.
Letterbox/pan-and-scan button groups and reduced overlay coordinates are
outside the subset. NAV sector, VOB, and cell IDs must match IFO; highlight
timing requires NAV timestamps before wrap. Transitions advance the epoch.

SourceForge PGC labels still time at `0xA2` and playback mode at `0xA3`;
dvdauthor 0.7.2 places infinite still `0xFF` at `0xA3`. The project infers
still time at `0xA3` and mode at `0xA2`. Still zero ends at once; 255 holds.
Button activation waits 120 ms unpaused. At an indefinite P4 still, `enter`
or video-window Enter activates the default;
`button N` activates 1–36 after validation against the latest NAV. Input
during route decode runs after the route. Host menu IFO cache holds 32 MiB;
P4 uses 2 MiB sector-rounded PSRAM IFO allocations with least-recent
eviction and 32 MiB retained handles. Failed reads or drive changes clear
it. Host decode holds 16 events; the window holds 32 pictures and 64 NAV/SPU
events of each kind.

## Subpictures and captions

An SPU is a bitmap overlay with SPUH, four-colour runs, control sequences,
palette/alpha, and field offsets. Assembly is at most 53,220 bytes and 256
control blocks; regional colour command 07 is rejected. Coordinates have
inclusive ends. SourceForge calls fields “small endian” but gives the
least-significant byte last; authored streams confirm big-endian words.
SPRM 2 bit 6 controls normal visibility. Forced SPU stays visible; this
agrees with `spumux` 0.7.2 [options](https://dvdauthor.sourceforge.net/doc/spumux.html)
(`force`, `start`/`end`, accessed 2026-09-18). SPRM 2 value 62 means no
stream; 63 is rejected. On a local menu, S cycles mapped tracks and T toggles
normal visibility. A track change restarts at the played position and
rebuilds active overlays during pre-roll.

GOP caption display, commands, and parity use FCC
[47 CFR 15.119 (2011)](https://www.govinfo.gov/content/pkg/CFR-2011-title47-vol1/pdf/CFR-2011-title47-vol1-sec15-119.pdf),
(d)–(j). DVD wrapper substitutes (accessed 2026-09-18) are McPoodle,
[SCC Format](https://www.geocities.ws/mcpoodle43/SCC_TOOLS/DOCS/SCC_FORMAT.HTML),
“Placement and Format of DVD Closed Caption User Data Packets,” and
PixelTools, [Closed Captioning Insertion](https://www.pixeltools.com/tech-tip-closed-captioning-existing.html),
“DVD Field 1 and DVD Field 2.” McPoodle prose says 16 rows, but its table
and FCC give 15; the project uses 15x32. Wrapper accepts `43 43 01 F8`,
ordered field tags, count, a truncated final segment, and zero padding; it
rejects both fields tagged `FF`. Unknown user data is ignored; malformed
recognized packets fail local decode.

The core holds CC1–CC4 memories, PAC/tab positions, duplicate controls,
pop-on, paint-on, roll-up, erase, backspace, and attributes. Bad parity is
dropped; text/XDS is suppressed. Picture-offset segments run in display
order before picture drops. Caption timing is 29.97 fps; each field is displayed once. Other timing
clears memories while A/V continues. C cycles off/CC1–CC4.
Restart keeps selection and clears memories. `DVDP4_CC_FONT` sets a TrueType
font. Host renders 15x32; P4 sends complete snapshots. Captions and
subpictures can coexist.

## Pause, seek, and tracks

[Controls](../README.md#controls) keep queued media and epoch on pause;
paused seek shows one frame. Title search follows PGC/NAV masks; menu time
search fails. UOP pause and
chapter/time masks are `0x80000` and `0x20` from
[Microsoft VALID_UOP_FLAG](https://learn.microsoft.com/en-us/windows/win32/api/strmif/ne-strmif-valid_uop_flag)
(updated 2024-02-22). NAV uses PCI/DSI sources above; closed GOP uses
H.262 (02/2000) 6.2.2.4, 6.3.8.

[DVD time search](SEEKING.md) covers safe-GOP scans, pre-roll, time maps,
scan windows, fallback, and cancellation. Pre-roll drops early pictures and
trims PCM at the selected rate's sample boundary. Live seek starts with
empty overlays; exact seek restores earlier captions and subpictures. Host storage permits 65,536 NAV
entries, 16 MiB subtitle units, and 4 MiB video units. P4 permits 65,536
NAV entries, 1 MiB selected subtitle bytes, 4,096 subtitle records, and
64 KiB video units. Host and P4 VOB reads use 32 sectors per request; P4
NAV scans use 16. P4 keys its PSRAM index by drive generation, VOB extents, cells, physical
subtitle stream. Failed reads clear the generation; selection restarts
keep the index.

Audio and subtitle switches use the played position from a fresh host
clock. Audio restarts through route-clamped seek and keeps pause state;
before an audio anchor it starts at route beginning. Clock correlation uses
90 kHz PTS; trimming uses the selected PCM rate. The optional
`generated_time_seeks_match_linear_video_audio_and_subtitles` test with
`DVDP4_SEEK_ISO` compares video/subtitle hashes and PCM count to linear
decode. AC-3 permits at most eight S16 levels peak difference from restarted
dither (ETSI TS 102 366 V1.4.1, 6.3.4); LPCM permits none.
