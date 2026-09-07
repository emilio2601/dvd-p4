# DVD-Video A/V MVP

## Objective

Play one title from a short, self-authored, unencrypted DVD-Video disc. The
ESP32-P4 owns drive control, filesystem and navigation interpretation,
demultiplexing, MPEG-2 decoding, and DVD LPCM unpacking. One portable companion
executable proxies raw drive commands and presents decoded PCM and video. K3 is
the first Linux deployment; replacing the proxy with a P4 USB-host backend must
not change the media pipeline.

```text
DVD drive <-- MMC --> host companion <-- USB CDC --> ESP32-P4
                         |                           |
                  audio + video sinks      UDF -> IFO -> VOB/PS
                                               -> MPEG-2 -> YUV420
                                               -> LPCM -> stereo PCM
```

## Current implementation

- `dvd-p4-mmc` supplies read-only MMC commands, checked 2048-byte block reads,
  and the frozen version-1 proxy protocol.
- `dvd-p4-udf` mounts the constrained UDF 1.02 profile and resolves contiguous
  `VIDEO_TS` file extents.
- `dvd-p4-mpeg-ps` incrementally routes video and private-stream payloads and
  associates PES PTS values with picture-source offsets.
- The P4 playback endpoint reads the numbered first-title VOB set, decodes
  MPEG-2 in presentation order, packs visible YUV420, and transmits it under
  receiver credit.
- The host provides Linux SG-v3/BSG-v4 passthrough, CPAL audio, Wayland/EGL
  video, rendered-sample clocking, late-frame drops, and generation-safe
  reconnects.

Synthetic silence currently drives the audio clock. IFO-directed title/cell
selection and DVD LPCM parsing are not implemented, so M3 is not complete.

## Controlled input

The acceptance fixture is a closed single-layer DVD-R or DVD+RW image with:

- UDF 1.02 and a DVD-Video-compliant `VIDEO_TS` tree;
- one title set, one program, and no menu dependency;
- MPEG-2 Main Profile/Main Level video within `MPEG2_SUBSET.md`;
- 48 kHz, 16-bit, two-channel DVD LPCM;
- aligned visible flashes and audio clicks for synchronization measurement;
- no CSS, region restriction, subtitles, multiple angles, or commercial input.

Acceptance fixtures, generation manifests, generated media, and decoded
derivatives remain outside the repository.

## Ownership and addresses

The host owns platform SCSI, link I/O, buffering, clocks, and presentation. It
does not open VOB files or interpret DVD metadata. Portable media crates remain
`no_std`; platform crates own allocation and operating-system services.

DVD address spaces must remain distinct types:

- absolute disc LBA;
- Video Manager-relative sector;
- Video Title Set-relative sector;
- logical VOB-set-relative sector;
- IFO-relative byte offset.

Conversions use checked explicit bases. When UDF and IFO independently locate
the same object, disagreement is a malformed-disc error. Split numbered VOB
files form one checked logical VOB set for navigation.

## Playback path

1. Detect media, clear unit attention, read capacity, and require 2048-byte
   logical blocks.
2. Mount the constrained UDF profile and locate `VIDEO_TS/VIDEO_TS.IFO`.
3. Select the first title and resolve its VTS, program chain, and cell sectors.
4. Map cell ranges across UDF VOB extents and read them incrementally.
5. Route MPEG-2 video and the selected DVD LPCM substream from Program Stream.
6. Preserve PES timestamps through video presentation reordering.
7. Decode visible YUV420 and unpack canonical interleaved signed little-endian
   48 kHz stereo PCM.
8. Transmit bounded frames and PCM. Schedule video against the audio device's
   rendered-sample position.

Sequential numbered-VOB playback is an intermediate step, not completion of
IFO-directed playback.

## Milestones

- **M0 — drive RPC:** preserve status, sense, residual, and data through the
  companion.
- **M1 — UDF:** resolve and read controlled `VIDEO_TS` files from raw sectors.
- **M2 — sequential A/V:** demultiplex a VOB extent, decode video and LPCM, and
  present synchronized output.
- **M3 — DVD-directed A/V:** select the first title and cells from IFO metadata
  and play the complete title.
- **M4 — direct drive:** run the same media pipeline through a P4 USB-host
  backend.

## Acceptance

M3 requires the controlled disc to:

- start from insertion without a configured file path or LBA;
- play the selected title completely with audible LPCM;
- keep drive, audio, video, parser, and frame-pool storage bounded;
- schedule by PTS and rendered audio rather than link arrival;
- survive clean end, short transfer, disconnect, and sense-bearing failures
  without losing framing;
- reproduce sector, decoded-video, and PCM digests across proxy runs; and
- meet an A/V offset and drift tolerance measured from the flash/click fixture.

M4 additionally requires matching media traces and output digests between the
proxy and direct-drive backends.

## Deferred

Menus and DVD VM execution, seeking UI, subtitles, multiple angles, seamless
branching, stream switching, CSS, damaged-disc recovery, general UDF, AC-3,
multichannel output, and noncanonical LPCM are outside this MVP.

## Provenance gates

- UDF is governed by ECMA TR/112 Part 7, UDF 1.02, clauses 6.9–6.9.2, and the
  ECMA-167 clauses recorded in `UDF_DESIGN.md`.
- MPEG-2 video is governed by `MPEG2_REFERENCES.md` and
  `MPEG2_SUBSET.md`.
- Program Stream is governed by ITU-T H.222.0 (10/2014), with the clause map in
  `MPEG_PS_DESIGN.md`.
- MMC and USB mass-storage transport are governed by the editions and clauses
  recorded in `MMC_DESIGN.md`.
- IFO/navigation and DVD LPCM require their own authorized clause maps before
  implementation.

Restricted DVD specifications, commercial disc sectors, and decoded commercial
derivatives remain outside the repository.
