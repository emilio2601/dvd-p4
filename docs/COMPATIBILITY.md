# Local ISO compatibility, 2026-09-18

## Scope and result

The local pass contains 11 ISOs. Five are existing playback test discs. Six
are generated menu, subtitle, and closed-caption fixtures. Source ISOs and
rendered media stay outside Git. These discs share source material and a
small set of authoring tools. This is local regression evidence, not general
DVD-Video conformance or broad commercial-disc compatibility.

All 11 pass IFO inspection, first-play sampling, and title 1 menu-return
checks. All 57 chapter-entry samples pass. A sample stops after at least 120
pictures at the next input poll, or at route end. The checks exercise NAV
identity, increasing video timestamps, audio decode, and selected overlays.
They do not measure speaker/display synchronization or traverse every button.

All six generated fixtures pass the existing complete menu-navigation test.
The four subtitle fixtures pass selection, forced display, and resume checks.
Both caption fixtures pass display-order and resume checks.
All five existing discs pass full title decoding with their default audio track. On the dual-audio
disc, full decodes of chapters 1, 6, and 11 also pass with audio track 2.

## Fixed blocker

M on a title-only disc previously returned `menu domain absent`. The window
propagated this error and stopped playback. The user menu request now does
nothing when the title set has no menu domain. Playback position and stored
resume state remain unchanged. Authored VM menu commands retain their error
checks.

The test failed before the fix and passed after it. A media-free test uses
independent IFO bytes. The macOS window also passed: two M requests retained
moving video and playback epoch 1. The recorded sample had 291 presented
pictures and no dropped pictures. Escape closed the player.

## Reproduction and records

See `TESTING.md`, Local ISO compatibility pass, for the optional test commands.
For full title decoding, use `decode-dvd IMAGE.iso` without chapter limits.
The local record directory is `/private/tmp/dvd-p4-compat`:

- `inventory.json`: input paths, SHA-256 digests, inspection commands and results.
- `paths.json`: first-play and chapter-entry command results.
- `menu-returns.json`: user menu and resume results.
- `authored-paths.json`: generated menu/subtitle/caption checks.
- `alternate-audio.json`: audio track 2 checks.
- `full-decodes.json`: complete title decode commands and results.
- `window-validation.json`: window command, binary digest, input digest, result.
- Numbered logs: command output, decoded counts, and hashes where applicable.

The checks use this project's binaries, not a third-party player oracle.
The generator manifests beside the fixture ISOs retain authoring tool versions,
commands, and asset digests. Workspace validation passes 578 tests; 8 optional
media tests are ignored by the default run. Formatting, Clippy, and the locked
fuzz build pass. No P4 integration is changed.

## Input identities

| ID | ISO label | Chapters | SHA-256 |
| --- | --- | --- | --- |
| 00 | Alchemy AC-3 chaptered | 11 | `e9687ea73b5af9287c07359015efb2664b76b5c3e4f8e4729741b2ebbebb0e85` |
| 01 | Alchemy AC-3 single chapter | 1 | `9fb9f1a5eadccc1c75ff16b0017c50265c909087edd32f0a0588fceb164c0c37` |
| 02 | Alchemy dual audio chaptered | 11 | `aee00fc2f4f466b8ecacb6206d4cbd804aad2887ad54be1edd46181db2ca7170` |
| 03 | Alchemy LPCM single chapter | 1 | `13bf95df4e3ec9a3e01eff5641308224fc06f9b827efc0e787e75b14a2ba5aab` |
| 04 | DVDP4_TEST_V1 | 21 | `2a74434508a4af7012032de6d400dafec75616af876a51c52327e06b5e96d93a` |
| 05 | dvd-p4-cc-standard | 2 | `1941c3256e0f562ecc1176915b9e1fc0315e7b8ee981ebb78064c957739b8185` |
| 06 | dvd-p4-cc-wide | 2 | `27f436fa088004f0828af6926fcbe22a72792fc2ee0b2ee522874c7038067974` |
| 07 | dvd-p4-menus-standard | 2 | `ae73c041ad905dd7008b1f9c6f4c8858912809bff0523133814c1df8edb10d8a` |
| 08 | dvd-p4-menus-wide | 2 | `fae4ed166bee2b1c7385f5b806e80aa327fd59bb947760984c0b0c794de27d4f` |
| 09 | dvd-p4-subtitles-standard | 2 | `786af8b9241e5e69ee7fa99764752f9fe7e74756e3f0ce620bafe7c89b603f80` |
| 10 | dvd-p4-subtitles-wide-v2 | 2 | `53fedec81df4393193080f79dc3924e6e98befb59d065c8a3cbd94775a37fa7d` |


## Full title decode results

All commands completed with exit status 0. The counts below are decoded
pictures and PCM sample frames, not presentation measurements. No audio header
disagreements or discarded audio tail bytes were reported. IDs refer to the
input table above. AC-3 chaptered and single-chapter variants produce identical
decoded video and audio hashes.

| ID | Video pictures | Audio sample frames | Video SHA-256 | Audio SHA-256 |
| --- | --- | --- | --- | --- |
| 00 | 162092 | 259584000 | `10268df863c970d5615b465975b232b54ddf5b178b0b52e62cb16087a9df7338` | `6c7434586fe8c71dbec3020d7f1389d7aabbd0aeead50fea1b6e2206a9b0c56b` |
| 01 | 162092 | 259584000 | `10268df863c970d5615b465975b232b54ddf5b178b0b52e62cb16087a9df7338` | `6c7434586fe8c71dbec3020d7f1389d7aabbd0aeead50fea1b6e2206a9b0c56b` |
| 02 | 162092 | 259584000 | `10268df863c970d5615b465975b232b54ddf5b178b0b52e62cb16087a9df7338` | `ae0548a00d8df4b09b1685d102c52fee7c0838bac316c0800504857156e04eb3` |
| 03 | 162092 | 259584000 | `10268df863c970d5615b465975b232b54ddf5b178b0b52e62cb16087a9df7338` | `ae0548a00d8df4b09b1685d102c52fee7c0838bac316c0800504857156e04eb3` |
| 04 | 141158 | 226080000 | `2e7b892640892d3ae7092c070519c44825d1ae1438d537134e70fe61683ca694` | `cebe359567ebb88105722ada898fa5777797f2c4e340aa0a41091b960086e992` |
