# DVD formats

Portable `no_std` crates parse the DVD-Video container layers (`docs/TESTING.md`).

## UDF

`dvd-p4-udf` mounts one read-only volume and one physical partition, walks the root and `VIDEO_TS` directories, and returns a file's single recorded extent as an absolute disc LBA plus byte length. A directory occupies up to 32 contiguous blocks, and a File Identifier Descriptor may straddle a block boundary (fixed two-block window). No existing DVD, player, or codec source was inspected.

Rejected: ISO 9660, writing, sparing, virtual and metadata partitions, extended file entries, allocation continuations, symbolic links, multiple file sets, general UDF. Validated: tag checksum, CRC bounds and value, tag location, reserved fields, partition bounds, allocation type, address arithmetic.

### Normative basis

[ECMA TR/112 Part 7, UDF 1.02, 1st edition, December 2023](https://ecma-international.org/wp-content/uploads/ECMA_TR-112-7_1st_edition_december_2023.pdf): 2.1.1-2.1.4, 2.2.3-2.2.6, 2.3.1, 2.3.2, 2.3.4-2.3.6, 2.3.10.1, 2.3.10.2, 6.5, 6.9-6.9.2 (DVD subset: one volume and partition, Strategy Type 4, single-extent files, eight-bit compressed names, root `VIDEO_TS`, read `VIDEO_TS.IFO` first).

[ECMA-167, 2nd edition, December 1994](https://dev.ecma-international.org/wp-content/uploads/ECMA-167_2nd_edition_december_1994.pdf): Part 3 7.1, 7.2, 8.4.2, 10.2, 10.5, 10.6 and Part 4 7.1-7.3, 8.5, 8.6, 14.1, 14.4, 14.6, 14.9, 14.14. ECMA TR/71, 1st edition, February 1998, identifies UDF 1.02 and ECMA-167 as the UDF Bridge basis for DVD read-only media.

### Address model

`DiscLba` and `PartitionLbn` are distinct types. A Type 1 partition map selects one Partition Descriptor. Checked: disc LBA = partition starting LBA + partition logical block number. Mount: read the anchor at physical LBA 256, scan the bounded Main Volume Descriptor Sequence, resolve the File Set Descriptor through the Logical Volume Contents Use long allocation descriptor, retain the root directory ICB. File Identifier Descriptors point to child ICBs. An accepted File Entry uses Strategy Type 4 and one recorded short allocation descriptor, converted to a checked absolute extent.

### Tests

The fixture builder assembles descriptors from literal field offsets with a bit-at-a-time CRC reference (production: nibble-at-a-time). Cases: the full walk, block-straddling identifiers, the directory bound, and each validation failure.

## MPEG program stream

`dvd-p4-mpeg-ps` parses the Program Stream layer of a VOB extent. Recognized: MPEG-2 pack headers, length-delimited system and packet units, program end, MPEG-2 PES optional headers, 33-bit PTS/DTS, video stream IDs, `private_stream_1`. Other kinds (`private_stream_2`, padding, maps, directories, MPEG audio) are length-checked and skipped. Rejected: zero PES packet length, a unit above 65,541 bytes. The caller supplies bounded unit storage, input can end at any byte, and the parser returns after one borrowed event. No existing DVD, player, or codec source was inspected.

`VideoPtsAssociator` records each PES PTS of one selected video stream against the picture start of the access unit it opens, keyed by absolute elementary-stream byte offset, for use after I/P/B reordering. An access unit opens at its sequence or GOP header when one precedes the picture start. A second PTS before an access-unit start is fatal. A full table discards its lowest-offset entry, and that picture's timing falls back to inference.

### Normative basis

[ITU-T H.222.0, October 2014](https://www.itu.int/rec/T-REC-H.222.0-201410-S/en): 2.4.3.6, 2.4.3.7 (PES packets, PTS applies to the first access unit that starts in the PES), 2.5.3.1, 2.5.3.2, 2.5.3.3, 2.5.3.4, 2.5.3.5, 2.5.3.6, 2.5.3.7 (pack, system header, PES layer).

### Tests

Byte strings are hand-assembled from the syntax clauses without the production encoders. Every split point is exercised. Negative cases cover each syntax check, truncation, and scratch bounds.

## DVD LPCM

`dvd-p4-dvd-lpcm` converts `dvd-p4-mpeg-ps::Event::PrivateStream1` to the companion PCM representation (`docs/COMPANION.md`). Input: one complete `private_stream_1` PES payload and its optional raw 33-bit 90 kHz PTS. No allocation, I/O, clock, thread, or logging work. Output: signed 16-bit little-endian PCM, interleaved left, right. No existing DVD, player, or codec source was inspected.

### Sources

DVD Specifications for Read-Only Disc, Part 3: Video Specifications, Version 1.14 is unavailable (`docs/PROVENANCE.md` exception), so no DVD Book clause is claimed. Substitutes, accessed 2026-09-07:

- Courtier-Dutton, "Audio pack for LPCM", <https://dvd.sourceforge.net/dvdinfo/lpcm.html>.
- US 2008/0225658 A1 (2008-09-18), [0006]-[0011], [0043], [0056]-[0071], [0090]-[0091], Figure 2, <https://patents.google.com/patent/US20080225658A1/en>: 80 samples per 48 kHz frame, frame bytes = width x samples x channels.
- EP 0 855 715 A2 (1998-08-05), DVD-Video Figures 5a, 8a-8c, Tables 11-12, <https://patents.google.com/patent/EP0855715A2/en>.
- US 6,112,170 (2000-08-29), Figures 1A-1D, <https://patents.justia.com/patent/6112170>.
- US 5,838,874 (1998-11-17), Figure 51B, <https://patents.google.com/patent/US5838874A/en>: the pointer counts from its own last byte.
- DVD-Audio Tools, "AOB file structure", sections "MPEG Syntax" and "LPCM Header", <https://dvd-audio.sourceforge.io/spec/aob.shtml>: 150-tick VOB frame, big-endian signed PCM.
- ITU-T H.222.0 (10/2014) 2.4.3.6, 2.4.3.7, 2.7.5: an audio PES with PTS holds the first byte of an access unit.

Frame: 80 x 2 x 2 = 320 bytes, 80 x 90,000 / 48,000 = 150 ticks.

### Payload layout

Offsets from the first byte of the `private_stream_1` PES payload:

| Offset | Size | Field |
| ---: | ---: | --- |
| 0 | 1 | `substream_id`: high five bits `10100`, low three bits select stream 0-7 |
| 1 | 1 | audio frames whose first byte lies in this payload |
| 2 | 2 | big-endian `first_access_unit_pointer` |
| 4 | 1 | emphasis, mute, reserved zero, five-bit audio-frame number |
| 5 | 1 | two-bit width, two-bit rate, reserved zero, channels minus one |
| 6 | 1 | dynamic-range-control value |
| 7 | ... | LPCM audio bytes |

For a nonzero count: `first_audio_frame_offset = 3 + pointer`, `continuation_bytes = pointer - 4`. A stereo sample frame is four bytes: left high, left low, right high, right low, each word signed two's-complement. The unpacker swaps each word's bytes and keeps left, right order. PES boundaries can split any byte.

### Access units and timestamps

An audio frame is the access unit. On the first accepted PES, bytes before the pointed byte are discarded, and that byte is global sample zero. Later packets keep all audio bytes, and the next boundary lies at `320 - (retained_bytes mod 320)` bytes (offset zero at zero phase). Header pointer and count are compared with that derivation on every packet. The expected pointer for a packet with no frame start is zero (project rule). Disagreement is reported with the expected values, moves no boundary, and rejects no packet.

The first PTS anchors the timeline at the sample that holds the pointed byte, or at the first sample the packet completes when the pointer is unusable. Later times: `time_720khz(sample) = unwrapped_pts_90khz * 8 + (sample - anchor_sample) * 15`. Raw PTS must be below 2^33. PTS values unwrap by forward modular distance, and a distance of at least 2^32 is rejected. Each later PTS resolves to its nearest sample, and that sample must have a byte in the packet that carries the PTS. Output reports the PTS's signed distance from its sample.

### Supported subset and rejection rules

Accepted: substream ID `0xa0..=0xa7`, zero reserved bits, width code 0 (16-bit), rate code 0 (48 kHz), channel code 1 (two channels).

Rejected: truncated headers, non-LPCM or changed substream IDs, nonzero reserved bits, other width, rate, or channel codes, any later format change, a synchronizing packet without a declared frame or with a pointer outside the payload, out-of-range or backward PTS, a PTS that resolves outside its packet (the caller starts a new decoder), a PTS on a packet with no audio bytes, incomplete final sample groups, insufficient output capacity, arithmetic overflow. Reported only: emphasis, mute, frame number, dynamic-range-control, header disagreement after synchronization.

A wrong first pointer is undetectable, and stays sample-aligned when payloads are multiples of four bytes.

### Bounded streaming and error model

`Decoder::push_packet` preflights header, synchronization, PTS, arithmetic, and output size against a copy of its fixed state, then writes output and publishes the next state. An error leaves decoder and output unchanged, so the caller can retry with a larger buffer. A successful call publishes every complete stereo sample frame and retains at most three input bytes. `finish` reports a trailing partial sample group.

### Black-box corroboration

Oracles, run 2026-09-07: FFmpeg 8.1.1, mplex 2.2.1, dvdauthor 0.7.2. All packets were accepted, output equalled the 1,920,000 source bytes, and every PTS resolved with zero distance. Source (`tone10.lpcm`: `-f s16be` copy; `tone10.m2v`: `testsrc=size=720x480:rate=30000/1001:duration=10`, `-c:v mpeg2video -b:v 2M`):

```sh
ffmpeg -f lavfi -i "sine=frequency=1000:sample_rate=48000:duration=10" \
  -af "aeval=val(0)|-val(0)" -f s16le -ar 48000 -ac 2 tone10.s16le
```

mplex (`mplex -f 8 -L 48000:2:16 -o mplex_av.mpg tone10.m2v tone10.lpcm`): 957 packets, all with PTS, every pointer, count, and PTS phase-derived, no disagreement report.

FFmpeg (`ffmpeg -i tone10.m2v -f s16le -ar 48000 -ac 2 -i tone10.s16le -c:v copy -c:a pcm_s16be -f dvd ff_av.mpg`): 953 packets, all with static header `a0 07 00 04 0c 01 80`, payload lengths multiples of four bytes. 117 carried a PTS on a 1024-sample input-frame boundary. Disagreement was reported on 940 of 952 continuation packets.

dvdauthor (`dvdauthor -o <dir> -t <input>`, then `-T`) passed both inputs' packets through unchanged.

| Artifact | SHA-256 |
| --- | --- |
| `tone10.s16le` (480,000 stereo frames) | `30dc3b578c1e8709cecbb0d0d80bd01f04424f245441e22f741439f39761fb6b` |
| `tone10.lpcm` | `eff0a0ad87641c748d476c9cce20f89f0db1c8a27de2dabbf3beded767417e07` |
| `tone10.m2v` | `08406fcf851d2d8d6ef05ea731e0805800c6d4c308b7eb72ffd6f6cc57f28f49` |
| `mplex_av.mpg` | `95a127a0f9ab5ee6ac0670570d5c0afa6280b2c6903563e06a068abdcb0efc5c` |
| `ff_av.mpg` | `fa88e530898732583f62d439fb38b7096977ab2e0d2e74f4529c670da4c98c04` |
| `VTS_01_1.VOB` from `mplex_av.mpg` | `6914c7433dc24d0df9c419cc1392c4471e6d870db815ab1ce5b9c87f7c3c7edd` |
| `VTS_01_1.VOB` from `ff_av.mpg` | `5f4b6fcd420c7fd2e0cdbf7e8df9d2f8f528a40bb24138c2363ee90647f33af6` |

DVD Book ambiguities: the zero-frame pointer value and whether a discontinuous PTS opens a new timeline. The crate chooses zero and continuity, and neither choice affects either oracle.

## DVD IFO metadata

`dvd-p4-dvd-ifo` borrows complete IFO byte slices. It has no allocation or I/O.
It reads VMG titles, VTS chapter references, PGC program maps, and cell ranges.
The host `inspect-dvd IMAGE.iso` and `decode-dvd IMAGE.iso` resolve IFO names
through UDF.
It limits each IFO to 8 MiB. It does not execute navigation commands.

### Sources and limits

DVD Specifications for Read-Only Disc, Part 3: Video Specifications, Version
1.14 is unavailable. The DVD-Book exception in `docs/PROVENANCE.md` applies.
No Book clause is claimed. Public syntax sources, accessed 2026-09-18:

- DVD SourceForge project, "Video Manager and Video Title Set IFO file headers",
  <https://dvd.sourceforge.net/dvdinfo/ifo.html>, header section.
- Same maintainer, "Tables specific to the Video Manager IFO",
  <https://dvd.sourceforge.net/dvdinfo/ifo_vmg.html>, TT_SRPT.
- Same maintainer, "Tables specific to the Video Title Set IFO",
  <https://dvd.sourceforge.net/dvdinfo/ifo_vts.html>, VTS_PTT_SRPT and VTS_PGCI.
- Same maintainer, "Program Chain structure",
  <https://dvd.sourceforge.net/dvdinfo/pgc.html>, header, command table,
  program map, cell playback information, and cell position information.

These pages have no stated revision. Their index credits the Ogle team and
MPUCoder. They are public format descriptions, not implementation source.
They do not constitute independent corroboration.

### Address model and validation

Integers are big-endian. Table sector pointers are relative to the IFO start.
Table byte pointers are relative to their table; PGC byte pointers are relative
to their PGC. End addresses are inclusive. Program and cell numbers start at 1.
`VobSector` is relative to the title VOB set, not the disc or an individual file.
This origin is inferred from the table context and checked against the local
generated disc. It is not independently established for other authoring tools.
The VMG title-set address has ambiguous wording in the substitute source.
It is not used: the host resolves `VTS_nn_0.IFO` through UDF instead.

The parser checks file, table, and subtable bounds, non-overlap, counts, ordered
program maps, chapter references, and ordered sector endpoints in each cell.
Project limits are 99 titles, 99 title sets, and 1,024 PGCs. PGC pointers must
increase. Each chapter list must have at least one entry. The first program
must start at cell 1. These are parser subset rules, not Book requirements.
Unparsed fields and tables are not validated. Command bytes remain opaque;
counts and storage bounds are checked. Angle flags, still times, and playback
mode are metadata. `LinearTitle` applies the selection rules below.
The separate `play-disc` route adds menus, commands, NAV packets, and
subpictures within the limits in `DVD_MENUS.md`. BUP recovery is not implemented.
The parser makes no claim about CSS or region support.

### Evidence

Tests use independently constructed byte arrays and literal field offsets.
They do not use production encoders or tables. Local generated-disc checks
compare title and chapter counts with the external fixture manifest. Input
files and derived media remain outside the repository. That check corroborates
this fixture only; it is not general DVD conformance evidence.

### Sequential chapter selection

`LinearTitle` selects an inclusive chapter range in one PGC. It resolves the
first program to its entry cell. The next chapter starts the excluded cell
range; the final chapter ends at the last cell. Cells stay in PGC order.
This direct title selection does not run the VMG first-play PGC.

The accepted subset has one angle, increasing chapter programs in one PGC,
sequential playback, no PGC links or still times, no pre or cell commands,
and either no post command or one unconditional `Exit`. Other command bytes
are rejected. The exact accepted `Exit` encoding is derived from DVD
SourceForge, "Virtual Machine Instruction Set - broken down by value",
<https://dvd.sourceforge.net/dvdinfo/vmi.html>, Type 1, Direct 1, CMP 0,
CMD 1 (accessed 2026-09-18; no revision stated). This uses the same unavailable
DVD Book exception. It does not add a general virtual machine.

Selected title audio must be 48 kHz AC-3 or 16-bit stereo LPCM. The PGC
control maps the logical track to a physical substream. Video must be MPEG-2 stream 0. Subpictures are rejected. Attribute syntax uses the
"Video Attributes" and "Audio Attributes" sections of `ifo.html` and
"PGC header" in `pgc.html`. The decoder also checks packet format.
Angle, interleave, seamless-angle, still, and command cells are rejected.
An STC discontinuity is accepted only at the first cell of the selection.
Selected cell sector ranges must increase and must not overlap. Gaps are
allowed; sectors in a gap are not read. No NAV-pack branch is followed.

## DVD AC-3 integration

The unavailable source is DVD Specifications for Read-Only Disc, Part 3:
Video Specifications. The packet boundary uses these public substitutes:

- James Courtier-Dutton, DVD SourceForge, "Audio pack for LPCM", header
  fields `sub_stream_id`, `number_of_frame_headers`, and
  `first_access_unit_pointer`, <https://dvd.sourceforge.net/dvdinfo/lpcm.html>.
- US6278838B1, "Peak-ahead FIFO for DVD system stream parsing", Figure 2
  and its AC-3 private-stream description, published 2001-08-21,
  <https://patents.google.com/patent/US6278838B1/en>.
- DVD SourceForge, "IFO file", "Audio Attributes", and "Program Chain",
  "PGC header", <https://dvd.sourceforge.net/dvdinfo/ifo.html> and
  <https://dvd.sourceforge.net/dvdinfo/pgc.html>.

Web access date: 2026-09-18. The SourceForge pages state no revision.
The patent corroborates the AC-3 substream IDs and four-byte header fields.
The pointer origin is a project inference from the shared audio header:
`payload_offset = 3 + pointer`, so pointer 1 starts AC-3 data at offset 4.
Generated mux output is used to check that inference. No player source is used.

`--audio N` selects a one-based logical IFO track. The PGC audio control maps
it to a physical substream. The selected track must be ordinary 48 kHz AC-3
(up to six channels) or 16-bit stereo LPCM. Other audio tracks are skipped.
Menus, karaoke, subpictures, and navigation limits are unchanged.

AC-3 data is assembled in a 3840-byte buffer. The first packet can contain a
continuation from a frame before the selected chapter; those bytes are skipped
up to the declared first frame. Subsequent pointers and counts must agree with
frame boundaries. A PTS applies to the first declared frame start. The initial
frame needs a PTS. Later timestamps must agree with 1536-sample frame increments
within one 90 kHz tick, including 33-bit wrap. A packet with no frame start must
not carry a PTS. Missing timestamps are inferred after the initial anchor.

Full frames pass both CRC checks before PCM delivery. A selected chapter range
can cut its last frame; only that bounded incomplete tail is discarded and
reported. A full-title selection rejects an incomplete tail. Decoder and clock
state persist across cells, and are recreated on a seek. A packet error is
fatal for the selection; preceding complete frames may already be delivered.

Playback uses ordinary Lo/Ro stereo coefficients, constant headroom, dialogue
normalization, and rounded S16LE output. LFE is omitted. The source is ETSI
TS 102 366 V1.4.1 (2017-09), 4.4.2.4, 4.4.2.5, 4.4.2.8, 6.6, and 6.8.1.
Compression and Annex D alternate mix preferences are not applied. The output
continues to use the player's 48 kHz stereo audio clock and seek epochs.


The host audio-track notice reads the IFO audio language type and two language
bytes from the same "Audio Attributes" section of `ifo.html`. Only declared
two-letter lowercase codes are shown; other values use `UND`. Track cycling
uses the validated PGC mapping and the same format limits as initial selection.
