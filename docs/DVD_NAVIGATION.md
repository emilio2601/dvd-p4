# DVD formats and navigation

A DVD's IFO files map titles and chapters to program chains (PGCs). A PGC
lists cells to play, their VOB sectors, and commands for entry, cell
completion, and exit.

By default, `play` runs the video manager's first-play commands. The disc
can start a title, show a menu, or play a clip first. Menu buttons carry
VM commands that can select a track or jump to another PGC. The host runs
the VM for local playback. In P4 first-play mode, the board runs it.

`--title` or `--chapter` enters the selected title directly. The host
runs its PGC pre-commands. The P4 uses the linear-title path described
below. See [playback options](CLI.md#playback).

## Title sets and direct titles

The host reads the manager IFO (`VIDEO_TS.IFO`) at startup and each
`VTS_nn_0.IFO` when navigation enters its title set. Navigation and decode
share the IFO bytes (32 MiB total) and VOB extents by domain. A failed
metadata read or a change in media generation or capacity clears the cache.

`dvd-p4-dvd-ifo` borrows big-endian IFO data. Table sector pointers start
at IFO origin, table byte pointers at table origin, and PGC byte pointers
at PGC origin; ends are inclusive. Program/cell IDs start at 1. `VobSector`
starts at the selected VOB set. UDF resolves the ambiguous VMG title-set
address as `VTS_nn_0.IFO`; IFO/UDF disagreement fails. Checks cover bounds,
overlap, counts, increasing PGC/program maps, and ordered cells. Limits:
99 titles, 99 title sets, 1,024 PGCs, 8 MiB per borrowed IFO.

A linear title has one angle, chapters in increasing program order within
one PGC, and sequential cells. Sector gaps are allowed. Pre- and cell-command
tables must be empty. The post table can also contain one unconditional
`Exit` (VM Type 1, Direct 1, CMP 0, CMD 1). The P4 permits
2 MiB per IFO and 1,024 chapters.

PGC controls map one-based audio and subtitle tracks to physical substreams.
The decoder selects the first MPEG-2 video stream it sees. Titles can be
silent. See [audio formats](AUDIO_FORMATS.md) for track support. Subpictures use
two-bit RLE, native-aspect mapping, and the PGC palette.

## Menus and commands

Menu selection prefers English, then the first available language. Routes
can contain video-only cells, silent menus, stills, or loops.
[Microsoft DVD Basics](https://learn.microsoft.com/en-us/windows/win32/directshow/dvd-basics)
(accessed 2026-09-29) describes menu and title domains.

VM types 0–3 support NOP, Goto, Break, Exit, jumps, calls, links, resume,
stream/highlight selection, register moves, arithmetic, RND, and
comparisons. Swap, counter mode, timers, and combined types 4–6 fail.
A table allows 1,024 instructions. A command-only path allows 128 transitions. Rejection restores registers, position, and resume
state. Diagnostics identify the feature, PGC, and command number. The host
window shows `Unsupported DVD action`. The P4 retains the current picture
and accepts another input.

### Button numbering

DVDInfo PCI/HLI (HLI_GI and BTN_IT, no revision, accessed 2026-10-09)
names the offset `btn_sn`. Apple's [DVD Studio Pro 4.1 User Manual](https://www.spectacle.co.uk/uploads/other%20media/Manual_DVD_Studio_Pro_4.pdf),
ch. 7 p. 248 (“Number Pad” and “Btn Offset”) and ch. 9 p. 329 (accessed
2026-10-09), explains its use. Subtract the offset (0–255) from the
entered number (1–291, `u16`). The result must be a local button ID (1–36)
within the numeric count. Cap that count at the number of button records.

Arrows, pointer hits, VM highlights, and forced selections use local IDs.
Highlight status 1 installs a mapping, 2 retains it, and 3 replaces only
commands. Enter activates the typed number. Navigation, pointer input, and
route changes clear the entry. Proxy `number N` uses the offset and
`button N` takes a local ID. Timing, pause, pending actions, and user
operation masks gate input. Invalid numbers preserve selection. Activation
highlights for 120 ms of unpaused time.

At the button-selection deadline, FOAC_BTNN activates the specified button.
Value 63 activates the current selection. An indefinite deadline leaves
the menu interactive. See Toshiba, [US5963704A](https://patents.google.com/patent/US5963704A/en),
Fig. 53 (1999), and Matsushita, [EP0830023A1](https://patents.google.com/patent/EP0830023A1/en),
Fig. 31, steps 231–234 (1998), accessed 2026-12-09.

M/`menu` calls the root menu and saves the title position. If the menu is
absent, playback continues. Active buttons take priority over chapter arrows.
For a VTS menu-to-menu `JumpSS` with set zero, use the current title set.
See DVDInfo, [VM jumps and calls](https://dvd.sourceforge.net/dvdinfo/vmi-jmp.html),
VTS menu domain, accessed 2026-12-09.

`tools/menus/button-fixtures.py --check` verifies `testdata/generated/nav/buttons.bin`
(Python 3.10+). The read-only disc check uses CSS, `DVDP4_BUTTON_DEVICE`,
`DVDP4_BUTTON_SET`, and comma-separated `DVDP4_BUTTON_PGCS`. It checks up
to 64 routes, with limits of 60 pictures and 60 seconds per route.

```sh
cargo test --locked -p dvd-p4-host --bin dvd-p4-host \
  local_drive_numeric_menu_pages -- --ignored --nocapture
```

`tools/dvd/check-button-numbering.py` checks its diagnostic log.
See [DVD audit](DVD_AUDIT.md) for route probes.

### Navigation operands and sources

RND operation 8 follows DVDInfo `vmi.html`, SET table, and Apple manual
chapter 14, “Creating Scripts,” “Randomly Playing Tracks” (accessed
2026-10-09). For positive source N, the result is 1–N. Zero fails without
state changes. DVD-lab Pro 2
[Operators](https://www.mediachance.com/dvdlab/helppro2/vm_operators.htm)
describes 0–N instead; Apple and checked nonzero disc choices support the
selected range. The platform supplies a seed; the VM owns no clock or I/O.

DVDInfo `vmi.html` Types 0/2 and `sprm.html` registers 1–3/13 (no revision,
accessed 2026-10-09) define stream and parental operands. `SetTmpPML`
accepts levels 1–8, raises SPRM 13 when needed, and jumps to the table line.
Policy retains higher access, including 15 (unrestricted), without prompts.
Conditions still apply. Supporting sources:
[Microsoft AcceptParentalLevelChange, Remarks](https://learn.microsoft.com/en-us/windows/win32/api/strmif/nf-strmif-idvdcontrol2-acceptparentallevelchange)
(2023-07-27, accessed 2026-10-09), and
[US20050047756A1](https://patents.google.com/patent/US20050047756A1/en)
(2005-03-03), “Mechanism for Coordinating Minimum Parental Level Branching,”
citing DVD-Video Book §4.6.4.1.

MMC-4 rev.5 §§6.27.3.2/6.33.3.6 define prohibited-region masks. DVDInfo
`ifo.html` VMG category and `sprm.html` SPRM 20 (accessed 2026-10-09)
define the IFO mask and enabled-player bits. Before first-play the platform
selects one compatible region, constrained by an enforcing drive. It never
writes the drive region. Region-free discs retain a valid player default.

VM probes allow 16 manager completions and 1,024 table steps.

```sh
cargo run -p dvd-p4-host --release --locked --example vm_diagnose -- /dev/sr0 menu:6 7 0
```

Arguments are domain (`manager`, `menu:N`, `title:N`), PGC, and table
(0 pre, 1 post, 2 cell). Overrides such as `14=2,s13=8` affect only probes.
Pre-table probes check rollback; they do not prove interactive reachability.
Set `DVDP4_MENU_ISO` for this test.

```sh
cargo test -p dvd-p4-host --test p4_engine generated_p4_unsupported_action_accepts_the_next_button_without_replay -- --ignored
```

### Angles, stills, and storage

Fixed angles follow DVDInfo `pgc.html` cell playback and `dsi_pkt.html`
SML_PBI (no revision, accessed 2026-10-09). `SetSTN` selects angle 1–9;
an absent angle fails. The planner follows same-angle DSI ILVU pointers
in playback and pre-roll. Each pointer must advance within the VOB extent;
VOB/cell IDs, VOBU ends, and ILVU ends must agree. Live angle switching is
unsupported. The cache holds 8,192 units, drops entries when full, and
clears on disc-generation or extent changes. A traversal allows 65,536
NAV visits, including hits. `tools/menus/angle-fixtures.py` generates
independent NAV fixtures.

SML_PBI and a disc check suggest an ILVU can cross an IFO cell boundary.
A cell can begin with Unit_End and no Unit_Start. The planner
validates the full ILVU against the VOB extent, clips reads to the cell end,
and starts the next cell at its IFO first sector.

DVDInfo DSI_GI `vobu_1stref_ea`, `vobu_2ndref_ea`, `vobu_3rdref_ea`
(accessed 2026-10-10) are relative to the NAV sector; zero means absent.
The first identifies the last I-picture sector. One reference is a still
candidate. At that boundary the decoder can release a complete frame
I-picture with temporal reference zero, keeping references and byte offsets.
Other pictures retain normal ordering. H.262 (02/2000), 6.3.9 and 7.12,
define temporal reference and output.
`tools/menus/still-fixtures.py --check` reproduces the synthetic boundaries.

DVDInfo PGC labels still time at `0xA2` and mode at `0xA3`; dvdauthor 0.7.2
emits infinite still `0xFF` at `0xA3`. The project uses still at `0xA3` and
mode at `0xA2`. Still 0 ends; 255 holds. `LinkTopCell` restarts the cell
without PGC pre-commands. `LinkNextPG`/`LinkPrevPG` use the program map;
the disc supplies wraparound. Missing relative programs fail. Title links
update chapter and SPRM 6/7 before commands. Source: DVDInfo
[VM Link subset](https://dvd.sourceforge.net/dvdinfo/vmi.html), no edition,
accessed 2026-10-16.

`--end-chapter` limits the title after pre-commands and ends before the
next chapter's completion commands. Leaving the title ends playback;
invalid limits fail. The PGC map gives chapter numbers after angle skips.
AC-3 and silent cells can share an epoch across declared clock resets
within a PGC, including fixed angles with compatible output. Cell commands
and stills end routes. NAV start/end times (`0x0c`/`0x10`) align successive
segments. AC-3 trims boundary overlaps under 32 ms. Other PTS jumps fail.
See [host clock segments](SEEKING.md#host-clock-segments).

Menu video is 720x480/576. Video, overlays, and pointer hits share a 4:3 or 16:9 viewport. H.262 (02/2000), second edition, §§6.3.3/6.3.6 define
display rectangles and exact sample aspect. NAV addresses and VOB/cell IDs
must match IFO; highlight times precede wrap.

The P4 caches sector-rounded IFOs in PSRAM (2 MiB each, 32 MiB retained).
It evicts the least recently used entry. Read errors and drive changes clear
the cache. Host decode queues 16 events. The window queues 32 pictures and
64 NAV/SPU events each. See the [companion protocol](COMPANION.md).

## Subpictures and captions

SPU overlays contain SPUH, four-colour runs, controls, palette/alpha, and
field offsets. Limits: 53,220 bytes and 256 control blocks. Command 07
regional colour fails. Coordinate ends are inclusive. DVDInfo's “small
endian” wording puts the least-significant byte last; generated streams
confirm big-endian words.

SPRM 2 bit 6 controls normal visibility; forced SPU remains visible.
This agrees with spumux 0.7.2 [force/start/end options](https://dvdauthor.sourceforge.net/doc/spumux.html)
(accessed 2026-09-18). SPRM 2 value 62 means no stream and 63 fails. Track changes restart at the
played position and restore overlays during pre-roll.

Caption display, commands, and parity follow
[FCC 47 CFR 15.119 (2011)](https://www.govinfo.gov/content/pkg/CFR-2011-title47-vol1/pdf/CFR-2011-title47-vol1-sec15-119.pdf),
(d)–(j). DVD wrapper substitutes are McPoodle
[SCC Format](https://www.geocities.ws/mcpoodle43/SCC_TOOLS/DOCS/SCC_FORMAT.HTML),
“Placement and Format of DVD Closed Caption User Data Packets,” and
PixelTools [DVD Field 1 and DVD Field 2](https://www.pixeltools.com/tech-tip-closed-captioning-existing.html)
(accessed 2026-09-18). McPoodle prose says 16 rows; its table and FCC say
15. The project uses 15x32.

McPoodle's [alternate published copy](https://www.theneitherworld.com/mcpoodle/SCC_TOOLS/DOCS/SCC_FORMAT.HTML),
same section (no revision, accessed 2026-10-09), defines five-bit pair count
in bits 1–5, extra field in bit 0, reserved bit 6, and starting field bit 7.
It also permits all-`FF` capture tags. The Geocities copy instead describes
a four-bit count and truncated final field. Disc metadata supports the
alternate copy. Publication order is unknown.

Caption packets start with `43 43 01 F8` and carry up to 63 field entries, alternating
`FF`/`FE` tags or all `FF`, and zero padding. Reserved bits, other tags,
short packets, and nonzero padding fail. Unknown user data is ignored.
Malformed recognized captions clear memories and disable captions for the
route; A/V continues.

Temporal references order caption words by display field, including repeats
and commands before skipped leading pictures. H.262 (02/2000), second edition,
§§6.3.12/7.12 define cadence. Exact rational 59.94 Hz field timing avoids
90 kHz rounding errors for three-field pictures. If a partial seek GOP
lacks timing, captions wait for the next complete GOP. Pre-roll updates caption memory. The
scheduler discards trailing excess entries.
Other field rates clear caption memory.

CC1–CC4 support PAC/tab, duplicate controls, pop-on, paint-on, roll-up,
erase, backspace, and attributes. Drop bad parity; suppress text/XDS.
Process each word once before picture dropping. Render one final snapshot
per picture. C cycles off and CC1–CC4.
`DVDP4_CC_FONT` selects a TrueType font. Restart keeps the channel and clears
caption memory. P4 sends full snapshots alongside SPU.

`tools/menus/caption-fixtures.py` (Python 3.10+) independently generates
`testdata/generated/captions/`. [Testing](TESTING.md) covers caption and pre-roll checks.

`platform/host/examples/caption_diagnose.rs` reads at most 8,192 sectors
from one VOB and prints wrapper/timing metadata without caption words.
It can use the libdvdcss and ffprobe binaries as black-box oracles.
Set a private player key for this check.

```sh
DVDCSS_CACHE=off DVD_P4_CSS_ORACLE_LIB=/path/to/libdvdcss.so.2 DVD_P4_DVD_FFPROBE=/path/to/ffprobe cargo run -p dvd-p4-host --release --locked --example caption_diagnose -- /dev/sr0 VTS_06_1.VOB 9095 949
```

## Pause, seek, and tracks

Pause keeps queued media and the current epoch. A paused seek shows one
frame. PGC/NAV user-operation masks govern title searches. Menus reject
time search. The pause and chapter/time masks are `0x80000` and `0x20`.
See [VALID_UOP_FLAG](https://learn.microsoft.com/en-us/windows/win32/api/strmif/ne-strmif-valid_uop_flag)
(2024-02-22), H.262 (02/2000) §§6.2.2.4/6.3.8 for closed GOPs,
[playback controls](CLI.md#playback-controls), and [time search](SEEKING.md).

Both platforms index up to 65,536 NAV entries and read VOBs in 32-sector
chunks. The host allows 16 MiB subtitle units and 4 MiB video units. The P4
allows 1 MiB of selected subtitle data, 4,096 subtitle records, and 64 KiB
video units. It scans NAV in 16-sector chunks and keys the PSRAM index by
drive generation, VOB extents, cells, and physical subtitle stream. Read
failure clears the generation. A track restart keeps the index.

Changing tracks preserves pause state and seeks to the host's played
position within the route. Before the first audio anchor, tracks restart
at route start. The player correlates 90 kHz PTS and trims by PCM sample.
With `DVDP4_SEEK_ISO`, `generated_time_seeks_match_linear_video_audio_and_subtitles`
compares video/subtitle hashes and PCM counts against linear decode. AC-3
allows eight S16 levels of restarted-dither peak error (ETSI TS 102 366
V1.4.1, 6.3.4); LPCM allows none.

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

[ECMA TR/112 Part 7, UDF 1.02, first edition (2023-12)](https://ecma-international.org/wp-content/uploads/ECMA_TR-112-7_1st_edition_december_2023.pdf),
2.1.1–2.1.4, 2.2.3–2.2.6, 2.3.1, 2.3.2, 2.3.4–2.3.6,
2.3.10.1–2.3.10.2, 6.5, 6.9–6.9.2; and
[ECMA-167, second edition (1994-12)](https://dev.ecma-international.org/wp-content/uploads/ECMA-167_2nd_edition_december_1994.pdf),
Part 3 7.1–7.2, 8.4.2, 10.2, 10.5–10.6 and Part 4 7.1–7.3,
8.5–8.6, 14.1, 14.4, 14.6, 14.9, 14.14. ECMA TR/71, first edition
(1998-02), names the DVD UDF Bridge basis.

`mpeg-ps` reads MPEG-2 packs, system units, PES, program end, video,
`private_stream_1`, audio 0xc0–0xdf and 33-bit PTS/DTS. It skips
`private_stream_2`, padding, maps, directories. Zero PES length or units
above 65,541 bytes fail. Chunks yield borrowed events. `VideoPtsAssociator`
binds PTS by picture offset and the PES with its first prefix byte.
Two PTS before a picture fail. Full tables evict the lowest
offset and infer its time. [H.222.0 (2014-10)](https://www.itu.int/rec/T-REC-H.222.0-201410-S/en),
2.4.3.6–2.4.3.7, 2.5.3.1–2.5.3.7.

The host and P4 use the NAV pack's presentation start time until the video
stream supplies a PTS. Seeking or resynchronizing clears the timestamp
association. [DVDInfo PCI_GI](https://dvd.sourceforge.net/dvdinfo/pci_pkt.html),
offset `0x0c` (accessed 2026-10-12).

## DVD format sources

The [DVD-Book exception](PROVENANCE.md#dvd-book-exception) covers *DVD
Specifications for Read-Only Disc, Part 3: Video Specifications*, v1.14.
SourceForge DVD-Video Information (no revision, accessed 2026-09-18)
documents [IFO headers](https://dvd.sourceforge.net/dvdinfo/ifo.html),
[VMG](https://dvd.sourceforge.net/dvdinfo/ifo_vmg.html),
[VTS](https://dvd.sourceforge.net/dvdinfo/ifo_vts.html),
[PGC](https://dvd.sourceforge.net/dvdinfo/pgc.html),
[VM commands](https://dvd.sourceforge.net/dvdinfo/vmi.html),
[registers](https://dvd.sourceforge.net/dvdinfo/sprm.html),
[operation masks](https://dvd.sourceforge.net/dvdinfo/uops.html),
[PCI/HLI](https://dvd.sourceforge.net/dvdinfo/pci_pkt.html),
[DSI/VOBU](https://dvd.sourceforge.net/dvdinfo/dsi_pkt.html), and
[SPU](https://dvd.sourceforge.net/dvdinfo/spu.html). Generated discs check disputed fields and origins.
