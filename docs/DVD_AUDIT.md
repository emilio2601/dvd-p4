# Read-only DVD audit

`dvd-p4-host audit-dvd` inventories DVD metadata and scans VOB syntax.
It uses project parsers. Sources and DVD-Book substitutes are in
[DVD navigation](DVD_NAVIGATION.md), [MPEG-2](MPEG2.md),
[audio formats](AUDIO_FORMATS.md), and [CSS](CSS.md).

The audit never writes sectors or drive regions. CSS uses bounded sessions
and supplied keys. Media stays in memory; reports contain metadata only.

## Syntax scan

```sh
cargo run -p dvd-p4-host --release --locked -- audit-dvd /dev/sr0 --report /tmp/dvd-audit.tsv
```

Inventory visits `VIDEO_TS` once, lists live entries, and checks standard
`VIDEO_TS.IFO/BUP/VOB` and `VTS_01`–`VTS_99` names (VOB parts 0–9), including
unreferenced sets. It compares IFO/BUP and parses every PGC/command table.
Nonstandard VOB names produce findings; other nonstandard bodies and
unallocated sectors are excluded. UDF requires recorded contiguous extents.
Parser rejection alone does not establish malformed media.

VOB scanning uses physical LBA order and 32-sector reads, with a PS check
per sector. Failed batches retry each sector once; a generation change
stops the audit. After 32 consecutive failures, the file stops with an
unread-remainder finding. Video assemblers are bounded per stream ID;
video/SPU state restarts at file boundaries. Interleaved angles are
inventoried, not joined for decode. Checks cover caption wrappers/parity,
LPCM headers, SPU control chains, NAV addresses, extra video extensions,
and uninterpreted data. Compressed audio, slices, and SPU pixels need decode.

TSV columns: type, scope, feature/finding code, count, details. Escape
backslash, tab, CR, and LF. Each file permits 4,096 groups with four example
locations each; overflow has a limit row. Locations include file sector,
LBA, elementary offset, and available PTS. After 128 retained packet
mappings, older start sectors have `approximate=true`; elementary offsets
remain exact within an assembler segment. Files, read holes, and assembler
rejections start new segments. A finding is not proof of malformed media.

VM support probes remove the command condition in a private machine and
try general-register values 0, 1, and 65535. They do not execute authored
navigation. A rejection is a possible support gap, not proof that a reachable
path fails. Register-dependent operands can change the result.

## Decode probes

`--decode-frames N` adds bounded headless decode checks. The tool selects
each distinct cell start in a title-referenced PGC, with each mapped audio
track. It also selects cells in each menu language and PGC. It uses the
production route decoder and first-angle resolver. It stores no video,
PCM, subtitle pixels, or caption text.

There are at most 4,096 cell/audio jobs. Each job stops at `N` pictures,
the cell end, a decoder error, or 120 seconds. `N` is in 1 through 10,000.
`--decode-budget N` sets a total picture limit (default 10,000). A decode
phase also has a 1,800-second limit. The report states the number of jobs
checked and expected. A failed job is separate from an intentional limit.
No decode check runs unless `--decode-frames` is supplied.

First-play completion probes use four deterministic random seeds and at
most 64 steps per seed. An authored wait or repeated state stops the probe.
Button commands have static support checks. These checks do not cover all
interactive states. All subtitle control streams have syntax checks;
decode probes do not select every subtitle track. Pre-roll at arbitrary
positions and display timing need separate playback tests.

`--seek-probes` adds picture comparisons with forward playback. It selects
the first cell/audio route for each title set, up to 16 sets. It reads a
60-picture reference prefix. It then tests positions 0.5 and 0.625 seconds
after the first picture, with a cold cache and a warm cache. Each test
compares up to 12 pictures at the same PTS. Short reference cells are
reported and skipped. Each decode has a 120-second limit. The phase has
a 600-second limit. Digests stay in transient memory and are compared by
the tool. No decoded media or digests are saved. These tests check video
pre-roll. They do not compare caption display state or subtitle pixels.

`nav_diagnose` reads a bounded VOB window and prints NAV field values and
parser outcomes. It prints no command bytes or media payload. Its field
source is SourceForge DVDInfo, [PCI/HLI packet layout](https://dvd.sourceforge.net/dvdinfo/pci_pkt.html),
no revision, access 2026-10-09: HLI_GI offsets `0x60`, `0x6E` through
`0x75`, and the `btn_md` table. This public syntax description is a
substitute for the unavailable DVD Book named in the navigation note.
For accepted NAV packets, the tool also prints `SetSTN` flags and operands.
Source: DVDInfo [VM instruction set](https://dvd.sourceforge.net/dvdinfo/vmi.html),
Type 2 `SetSTN` rows, no revision, access 2026-10-09. A direct operand is
an immediate value. The other form identifies a register.

```sh
cargo run -p dvd-p4-host --release --locked --example nav_diagnose -- /dev/sr0 VTS_06_0.VOB 135777 1
python3 tools/dvd/check-nav-failures.py ./target/release/examples/nav_diagnose /dev/sr0 /tmp/dvd-audit.tsv > /tmp/nav-windows.log
python3 tools/dvd/summarize-audit.py /tmp/dvd-audit.tsv --nav-samples /tmp/nav-windows.log --output /tmp/dvd-audit.md
```

`check-nav-failures.py` samples the first 512 sectors of each failed menu
route. It clips each window to the cell end. There are at most 64 unique
windows. `--sectors N` changes the window length, in 1 through 8,192.
This is a targeted diagnosis. It does not rescan each complete menu cell.

```sh
cargo run -p dvd-p4-host --release --locked -- audit-dvd /dev/sr0 --report /tmp/dvd-audit.tsv --decode-frames 60 --decode-budget 30000 --seek-probes
python3 tools/dvd/summarize-audit.py /tmp/dvd-audit.tsv --output /tmp/dvd-audit.md
```

TSV retains all attempts; summaries use the latest `begin` per VOB and
separate features from findings. Per-file coverage survives invocations.

## Limits and restart

`--metadata-only` omits the VOB scan. `--max-sectors N` bounds a scan run.
`--resume` appends to an existing report and skips completed VOB files.
It verifies a SHA-256 identity over IFO contents and resolved VOB extents.
A partial file is scanned again from its start. The identity check is not
a full-media checksum. Changing payload bytes with unchanged metadata is
outside this restart check.

```sh
cargo run -p dvd-p4-host --release --locked -- audit-dvd /dev/sr0 --report /tmp/dvd-audit.tsv --resume
```

A clean syntax scan does not prove full codec decode, all navigation states,
seek correctness, display timing, or P4 throughput. The report must preserve
these limits. Physical P4 checks need a board.

## Reproducible local check

Generate a self-authored DVD with the independent generator and black-box
authoring binaries. Keep media outside Git.

```sh
python3 tools/menus/generate.py /tmp/audit-fixture --captions
cargo run -p dvd-p4-host --release --locked -- audit-dvd iso:/tmp/audit-fixture/menus.iso --report /tmp/audit-fixture.tsv --decode-frames 30 --decode-budget 2000
python3 tools/dvd/summarize-audit.py /tmp/audit-fixture.tsv --output /tmp/audit-fixture.md
python3 -m unittest discover -s tools/dvd -p 'test_*.py'
python3 tools/dvd/check-audit.py ./target/release/dvd-p4-host /tmp/audit-fixture/menus.iso
```

`check-audit.py` uses a self-authored ISO. It checks the sector limit,
refusal to overwrite a report, refusal to resume a different metadata
identity, complete-file restart, and cell-prefix decode. It stores the
test report in a temporary directory. It also checks that seek pictures
match forward playback. Use a fixture with no parser
rejections. The command does not access a physical drive.

## VM table probes

Read-only examples for parental-level branching:

```sh
target/release/examples/vm_diagnose /dev/sr0 manager 9 0
target/release/examples/vm_diagnose /dev/sr0 manager 6 1 0=0,s13=4
```

The second command overrides probe registers. Table probes do not prove all
interactive paths. See [navigation](DVD_NAVIGATION.md#navigation-operands-and-sources).
