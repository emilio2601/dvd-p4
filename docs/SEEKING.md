# Local pause and time search

## Sources

DVD Specifications for Read-Only Disc, Part 3: Video Specifications is not
available. The DVD-Book exception in PROVENANCE.md applies. Format inputs:

- DVD-Video Information, SourceForge dvd project, no numbered revision,
  accessed 2026-09-18: PCI_GI `vobu_s_ptm`, `vobu_e_ptm`, and DSI_GI
  `nv_pck_lbn`, `vobu_ea`, VOB and cell identifiers.
  https://dvd.sourceforge.net/dvdinfo/pci_pkt.html
  https://dvd.sourceforge.net/dvdinfo/dsi_pkt.html
- ITU-T H.262 (02/2000), second edition, 6.2.2.4 and 6.3.8: group header and
  closed-GOP semantics. The existing MPEG parser supplies the fields.
- Microsoft, VALID_UOP_FLAG API reference, updated 2024-02-22, constants
  Play_Chapter_Or_AtTime and Pause_On: masks 0x20 and 0x80000.
  https://learn.microsoft.com/en-us/windows/win32/api/strmif/ne-strmif-valid_uop_flag

No external implementation is used. A web search returned an implementation
snippet while locating UOP documentation. It was not used; the Microsoft API
reference above supplies the masks.

## Controls and clocks

Space toggles pause. J/L seek backward/forward by 10 seconds. Shift+J/L
use 60-second steps. The window title shows the current stream time. These controls
apply to local playback; time search applies to titles, not menu domains.
DVD navigation observes the current PGC/NAV pause and time-search prohibitions.
Chapter and menu arrow controls keep their existing functions. Menu buttons
and menu calls wait until playback is resumed.

Pause holds audio samples and the audio presentation clock. Resume shifts the
pending device-clock segments by the measured pause interval. Silent video,
end-of-audio video, and menu deadlines retain their remaining time. Queues
remain bounded. A seek while paused decodes a preview and stays paused.

## Seek boundary

The host builds one cached index for the selected VOB files and cell ranges.
The first time search scans program-stream packets without reconstructing
video or audio. Subsequent searches reuse the index. It records at most
65,536 NAV entries and 16 MiB of complete subtitle units. All allocation and
I/O remain in platform code.

A fast restart needs a sequence header and a closed first GOP in its VOBU.
It must not split a subtitle unit. The host selects an eligible VOBU at least
one second before the requested time, when available. It restores earlier
subtitle packets, decodes the short pre-roll, drops earlier pictures, and
trims PCM at a 48 kHz sample boundary. New epochs cancel old worker requests
and discard old media. No compressed stream or decoded output is modified.

If DVD CC packets are present, or the subtitle cache exceeds its bound,
playback retains full pre-roll to reconstruct state. If no safe GOP exists
before the target, it also uses full pre-roll. Time search stays within the
current sequential route or the direct command's selected chapter range.
NAV timestamps must increase; wrapped or discontinuous NAV times use full
pre-roll. Index errors retain the existing decode path. With a valid index, requests
are clamped to the route start and the final
100 milliseconds (or final VOBU start if shorter).
P4 playback and transport are unchanged.

## Validation

The optional `generated_time_seeks_match_linear_video_audio_and_subtitles`
test uses `DVDP4_SEEK_ISO`. It compares seeks with linear decoding at a later
point, an earlier point, before route start, and past route end. Video and
subtitle hashes must match exactly. Audio sample counts must match. The
fixture permits a peak difference of eight S16 levels because restarting
AC-3 changes its independent dither phase (ETSI TS 102 366 V1.4.1, 6.3.4;
see AC3.md). Observed peak error is four levels. This tolerance does not apply
to LPCM and does not establish a general AC-3 conformance bound.

The ordinary tests check seek clamping, safe restart selection, and pause
clock/queue preservation. Existing worker tests cover cancellation while
queues are full and subtitle/caption reconstruction at resume.
