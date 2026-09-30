# DVD formats and navigation

`dvd-ifo` and the portable navigation core read IFO metadata and choose bounded
playback routes. Platform code owns UDF reads, buffers, clocks, input, and
rendering. The DVD Specifications for Read-Only Disc, Part 3: Video
Specifications, Version 1.14 is unavailable. The DVD-Book exception in
`docs/PROVENANCE.md` applies; no DVD Book clause is claimed. No player, codec,
filesystem, or authoring implementation source was used.

## Disc container

`dvd-p4-udf` mounts one read-only UDF 1.02 volume and physical partition. It
walks the root and `VIDEO_TS` directories and returns one recorded file extent
as an absolute disc LBA and byte length. `DiscLba` and `PartitionLbn` are
distinct: disc LBA is the checked sum of partition start and logical block
number. Mount reads the anchor at physical LBA 256, scans a bounded Main Volume
Descriptor Sequence, resolves the File Set Descriptor through the Logical
Volume Contents Use descriptor, then follows root and child ICBs. A File Entry
uses Strategy Type 4 and one recorded short allocation descriptor. A directory
occupies at most 32 contiguous blocks; a File Identifier Descriptor can cross
a block boundary in a fixed two-block window. The reader checks tag checksum,
CRC bounds/value, tag location, reserved fields, partition bounds, allocation
type, and address arithmetic. It rejects ISO 9660, writes, sparing, virtual
or metadata partitions, extended entries, allocation continuations, symbolic
links, multiple file sets, and general UDF.

UDF sources: [ECMA TR/112 Part 7, UDF 1.02, first edition, December 2023](https://ecma-international.org/wp-content/uploads/ECMA_TR-112-7_1st_edition_december_2023.pdf),
2.1.1–2.1.4, 2.2.3–2.2.6, 2.3.1, 2.3.2, 2.3.4–2.3.6, 2.3.10.1–2.3.10.2,
6.5, 6.9–6.9.2; [ECMA-167, second edition, December 1994](https://dev.ecma-international.org/wp-content/uploads/ECMA-167_2nd_edition_december_1994.pdf),
Part 3 7.1, 7.2, 8.4.2, 10.2, 10.5, 10.6 and Part 4 7.1–7.3, 8.5, 8.6,
14.1, 14.4, 14.6, 14.9, 14.14. ECMA TR/71, first edition, February 1998,
names UDF 1.02 and ECMA-167 as the DVD read-only UDF Bridge basis. The fixture
builder uses literal field offsets and an independent bit-at-a-time CRC.

`dvd-p4-mpeg-ps` parses MPEG-2 packs, length-delimited system/packet units,
program end, PES optional headers, 33-bit PTS/DTS, video IDs, and
`private_stream_1`. It length-checks and skips `private_stream_2`, padding,
maps, directories, and MPEG audio. It rejects zero PES length and units above
65,541 bytes. The caller owns bounded unit storage; input may end at any byte;
each call yields one borrowed event. `VideoPtsAssociator` binds the selected
video PES PTS to the access unit's picture-start byte offset so I/P/B reorder
does not exchange timestamps. A preceding sequence or GOP header opens that
access unit. A second PTS before its start is fatal. When full, the table
drops its lowest-offset entry and that picture uses timing inference.

Program Stream source: [ITU-T H.222.0, October 2014](https://www.itu.int/rec/T-REC-H.222.0-201410-S/en),
2.4.3.6–2.4.3.7 (PTS and access units) and 2.5.3.1–2.5.3.7 (pack, system
header, PES). Tests assemble bytes from these clauses without production
encoders, feed every split point, and cover truncation and storage bounds.

## Format sources

The SourceForge dvd project’s DVD-Video Information pages have no numbered
revision (accessed 2026-09-18). Use [IFO headers](https://dvd.sourceforge.net/dvdinfo/ifo.html),
[VMG tables](https://dvd.sourceforge.net/dvdinfo/ifo_vmg.html),
[VTS tables](https://dvd.sourceforge.net/dvdinfo/ifo_vts.html),
[PGC fields](https://dvd.sourceforge.net/dvdinfo/pgc.html),
[VM instructions](https://dvd.sourceforge.net/dvdinfo/vmi.html),
[registers](https://dvd.sourceforge.net/dvdinfo/sprm.html),
[user-operation masks](https://dvd.sourceforge.net/dvdinfo/uops.html),
[PCI/HLI](https://dvd.sourceforge.net/dvdinfo/pci_pkt.html),
[DSI/VOBU](https://dvd.sourceforge.net/dvdinfo/dsi_pkt.html), and
[subpicture syntax](https://dvd.sourceforge.net/dvdinfo/spu.html).
These descriptions share a maintainer and are not independent corroboration.
Generated discs check the stated address origins and disputed fields; their
manifests hold authoring versions, commands, and digests.

## IFO addresses and direct titles

`dvd-p4-dvd-ifo` borrows a complete IFO slice. Integers are big-endian. A table
sector pointer is relative to the IFO start; a table byte pointer is relative
to its table; a PGC byte pointer is relative to its PGC. End addresses are
inclusive. Program and cell numbers start at 1. `VobSector` is relative to
the selected VOB set, not the disc or one VOB file. The VMG title-set address
has ambiguous wording in the substitute; the project resolves
`VTS_nn_0.IFO` through UDF instead. IFO and UDF disagreement is malformed.

The parser reads VMG titles, VTS chapter references, PGC maps, and cell ranges.
It checks bounds, non-overlap, counts, increasing PGC pointers and program
maps, and ordered cell endpoints. Limits: 99 titles, 99 title sets, 1,024
PGCs, and 8 MiB per borrowed IFO. `LinearTitle` accepts one angle, chapters
in increasing programs of one PGC, sequential cells, no pre/cell commands,
and either no post command or one unconditional `Exit` (SourceForge VM
instruction Type 1, Direct 1, CMP 0, CMD 1). It rejects links, stills,
interleave, seamless angles, and unsupported commands. A selected route reads
only its ordered cell sectors; gaps are permitted. It does not run VMG
first-play. The proxy uses a smaller 2 MiB IFO file limit and at most 1,024
chapters.

Logical audio and subtitle tracks start at 1. PGC controls map them to physical
substreams. Audio must be 48 kHz AC-3 (up to six channels) or 16-bit stereo
LPCM; a title with no declared audio is valid. Video must be MPEG-2 stream 0.
A subtitle track needs supported two-bit RLE and a native-aspect PGC mapping.
The route retains the selected PGC palette. Selected packet formats are checked
again by their decoders. BUP recovery, CSS, and region handling are outside
this subset.

## Menu route and commands

`play iso:IMAGE.iso` starts in the disc's first-play domain. The disc can open
a menu or start a title. `--first-play` requests this path explicitly.
`--title`, `--chapter`, or `--end-chapter` selects a direct title route.
`play DRIVE` uses the same controls. [Microsoft, DVD Basics](https://learn.microsoft.com/en-us/windows/win32/directshow/dvd-basics)
(accessed 2026-09-29) describes the first-play domain and the next menu or
title domain.
The host supports arrow and pointer button input, Enter activation, M menu
call with title resume, and Escape close. An M request on a title-set without
menus leaves playback and resume state unchanged. The shared navigator executes
first-play and button commands, selects streams, resolves menu/title routes,
and retains return state. The command core supports types 0–3: NOP, Goto,
Break, Exit, title/menu jumps and calls, PGC/program/cell/chapter links,
resume, stream/highlight selection, register moves, arithmetic, and comparisons.
It rejects swap, random, counter mode, navigation timers, parental operations,
and combined types 4–6. Each command table has a 1,024-instruction budget;
command-only navigation has at most 128 transitions. Failure publishes no
partial register change.

The host resolves an English menu language or the first authored language. It
supports sequential cells, menu and title domains, AC-3 or stereo LPCM,
silent menus, stills, and loops. Menu video must be 720x480 or 720x576 and
match IFO size/aspect. A native 4:3 or 16:9 viewport transforms video,
overlays, and button bounds together; input in black bars is rejected.
Letterbox/pan-and-scan button groups and reduced-size overlay coordinates are
not supported. NAV sector, VOB, and cell identities must match the IFO route.
NAV timestamp wrap is not supported for highlights. Playback transitions
cancel old decode and advance the presentation epoch.

The SourceForge PGC table labels still time at `0xA2` and playback mode at
`0xA3`. Independently authored dvdauthor 0.7.2 menus store an infinite still
as `0xFF` at `0xA3` and zero at `0xA2`. The project reads playback mode at
`0xA2` and still time at `0xA3`; this correction is a documented inference.
`MenuTiming` pauses action and still deadlines. A still value of zero ends at
once; 255 holds indefinitely. Button activation waits 120 ms of unpaused
time. The P4 can start at first-play, resolve menu and title routes, and
execute a forced button action. On an indefinite menu still, it waits for a
button command. Use `play DRIVE --p4 LINK` on the host. Press Enter in the
video window, or enter `enter` on host standard input, to activate the
authored default button. Enter `button N` to activate button N (1 through 36).
The P4 checks the button against the last NAV packet in the route. Arrow and
pointer input are not connected to the P4 menu path. A button command sent
during route decoding takes effect after that route finishes.

A menu IFO cache may retain 32 MiB on the host. The P4 retains 2 MiB of
sector-rounded PSRAM IFO allocations per session and evicts least-recently
used entries. A handle can outlive eviction; the navigator separately bounds
retained bytes to 32 MiB. Failed reads or media-generation changes clear the
cache. The host decode channel holds 16 events; the window holds at most 32
pictures and 64 queued NAV/SPU events of each kind.

## DVD subpictures and closed captions

DVD subpictures are bitmap overlays. The packet source above defines SPUH,
four-colour runs, control sequences, palette/alpha, and field offsets. Assembly
is limited to 53,220 bytes and 256 control blocks; regional colour-change
command 07 is rejected. Coordinates have inclusive endpoints. The
SourceForge source says “small endian” but describes the least-significant
byte last; the project reads big-endian words, checked with authored streams.
Normal visibility follows SPRM 2 bit 6. A forced-display SPU remains visible
when normal subtitles are off. `spumux` 0.7.2 [authoring options](https://dvdauthor.sourceforge.net/doc/spumux.html)
(`force`, `start`/`end`, accessed 2026-09-18) corroborate this rule. SPRM 2
value 62 means no stream; special value 63 is rejected. With
local `play SOURCE` on a menu route, S cycles mapped subtitle tracks and T toggles
normal visibility; menu subpictures remain enabled. A track change restarts at the played position and
reconstructs active overlays during pre-roll.

DVD GOP closed-caption packets use FCC [47 CFR 15.119 (2011)](https://www.govinfo.gov/content/pkg/CFR-2011-title47-vol1/pdf/CFR-2011-title47-vol1-sec15-119.pdf),
parts (d)–(j), for display, commands, and parity. DVD wrapper substitutes are
McPoodle, [SCC Format](https://www.geocities.ws/mcpoodle43/SCC_TOOLS/DOCS/SCC_FORMAT.HTML),
“A Technical Explanation of Placement and Format of DVD Closed Caption User
Data Packets,” and PixelTools, [Closed Captioning Insertion](https://www.pixeltools.com/tech-tip-closed-captioning-existing.html),
“DVD Field 1 and DVD Field 2”; both accessed 2026-09-18, no numbered revision.
McPoodle prose says 16 rows, but its table and the FCC specify 15; the project
uses 15 rows by 32 columns. The wrapper accepts `43 43 01 F8`, ordered field
tags, count, a truncated final segment, and zero padding. It rejects the
variant that tags both fields `FF`. Unknown user data is ignored; a malformed
recognized packet fails local decode.

The portable core decodes CC1–CC4 memories, base and special characters, PAC
and tab positions, duplicate controls, pop-on, paint-on, roll-up, erase,
backspace, and attributes. It suppresses text services and XDS. It discards
bad-parity pairs; FCC replacement-block recovery, extended alphabets,
loss-of-data timeout, and animated roll-up are not implemented. Caption
segments attach to picture source offsets and temporal references, then run
in display order before picture drops. The current route requires 29.97 fps
without repeated fields. Unsupported timing clears captions for that route
while audio/video continue. Film-rate, soft-telecine, and ATSC GA94 mapping
need independent packet-to-field evidence before support.

C cycles off and CC1–CC4. Caption selection persists across route restarts;
new route decoding resets memories. `DVDP4_CC_FONT` selects a local TrueType
font for visible host captions. Rendering uses a 15-by-32 grid in native video
coordinates and a platform glyph adapter. A complete snapshot travels with
each displayed picture on the P4 proxy; an absent snapshot clears captions.
DVD subpictures and closed captions can display together. A chapter entry
cannot reconstruct caption state from earlier chapters without later commands.

## Pause, seek, and track changes

Space pauses local playback; J/L seek by 10 seconds and Shift+J/L by 60.
Pause holds queued audio, video deadlines, silent clocks, menu deadlines, and
the current epoch. A seek while paused shows one preview in the new epoch and
stays paused. The proxy uses `VideoGate` for that one frame. Title search obeys
PGC/NAV operation masks; menu routes do not accept time search. The UOP masks
for chapter/time search and pause are `0x20` and `0x80000`, from Microsoft
[VALID_UOP_FLAG](https://learn.microsoft.com/en-us/windows/win32/api/strmif/ne-strmif-valid_uop_flag)
(updated 2024-02-22). NAV time fields use the PCI_GI and DSI_GI sources above;
closed-GOP semantics use H.262 (02/2000) 6.2.2.4 and 6.3.8.

The shared seek scanner reads Program Stream and NAV records without decoding
PCM or pixels. A fast restart needs a sequence header and a valid first GOP
in its VOBU, at least one second before the target when available, and must
not split a subtitle unit. Pre-roll drops pictures before the target and
trims PCM on a 48 kHz sample boundary. An exact seek restores subtitles and
captions from the title start. A live seek starts their state empty and
decodes the local pre-roll. Invalid NAV time or no safe GOP uses full pre-roll.
Subtitle storage limits apply to exact index scans. Drive failures propagate;
index or resource failure falls back to a bounded NAV-only scan. Valid targets
are clamped to the route start and final 100 ms (or final VOBU start).
A new epoch cancels old requests and drops old media.

On the host and P4, a live title seek first tries a NAV time search and a
local GOP scan. It decodes from about ten seconds before the requested time.
This starts new caption and subtitle state. Text or a subpicture that began
before the restart can be absent until the next command or subpicture arrives.
The IFO caption flags are at VTS video-attribute byte `0x201`, bits 7 and 6
(SourceForge IFO header, "Video Attributes"). The local search uses a
validated IFO time-map hint when one is available. Otherwise it uses sector
binary lookup for a NAV before the target by two seconds and reads at most
512 sectors after each probe. It then reads forward through the target NAV.
It tries four, eight, and sixteen-second starts if needed. The host retains
read sectors between stages. An open GOP restart drops
leading B pictures if the older reference is absent. This follows H.262
(02/2000) clauses 6.2.2.4 and 6.3.8. A later seek reads forward from the
retained NAV point when its estimated distance is at most 6,500 sectors.
The forward read has the same hard limit. A zero VTS time-map pointer at
`0xD4` selects binary lookup when forward reading costs more. An invalid
probe or unsafe local GOP uses the complete index.
See `docs/SEEKING.md` for its cost and state rules.

Host index limits: 65,536 NAV entries, 16 MiB subtitle units, 4 MiB video unit,
32 sectors per read. P4 limits: 65,536 NAV entries, 1 MiB selected-stream
subtitle bytes, 4,096 subtitle records, 64 KiB video unit, 16 sectors per
read for NAV scanning. P4 VOB playback reads 32 sectors per request. For stateful
routes, the P4 keeps one PSRAM index keyed by drive generation, VOB extents,
selected cells, and physical subtitle stream. A failed MMC completion or
transport error advances the generation; a pipeline failure clears the cache.
An ordinary selection restart retains it. A zero, partial-sector, or excess
read is an error. Sector batches send bounded progress notifications so a
pre-roll with no output does not stall its reader.

An accepted audio-track change saves the played-sample position, not the end
of queued PCM. The host sends a fresh clock before the request. The new track
restarts through the same route-clamped seek path; pause state is retained.
Before an audio anchor exists, start at route beginning. Clock correlation
uses 90 kHz PTS precision; output trimming uses 48 kHz sample boundaries.
A subtitle-track change uses the same played position but retains its mapped
physical stream and active overlay state. The optional
`generated_time_seeks_match_linear_video_audio_and_subtitles` test compares
seeks with linear decode using `DVDP4_SEEK_ISO`. Video/subtitle hashes and PCM
counts must match. AC-3 PCM allows at most eight S16 levels of peak difference
because independent dither restarts (ETSI TS 102 366 V1.4.1, 6.3.4); LPCM
has no such tolerance.
