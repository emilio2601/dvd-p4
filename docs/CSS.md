# Content Scramble System

`dvd-p4-css` provides scalar CSS authentication, key decryption, and DVD
sector descrambling in `no_std`. Platforms own transport and key storage.

## Input records

The [CSS exception](PROVENANCE.md#css-documentation-exception) permits document
prose, equations, and diagrams. Implementation source and external tests remain
prohibited.

| Source | Revision and sections | Lineage |
| --- | --- | --- |
| David S. Touretzky, [The CSS Decryption Algorithm](https://groups.csail.mit.edu/mac/users/hal/css/css.html) | v2.1, 2000-07-09; key hierarchy, sector layout, substitution and bit reversal | Names an anonymous LiViD posting and Derek Fawcus's css-auth source. |
| Frank A. Stevenson, [Cryptanalysis of Contents Scrambling System](https://www.cs.cmu.edu/~dst/DeCSS/FrankStevenson/analysis.html) | 1999-11-08, updated 1999-11-13; §§1–3, key verification, stream combination, mangling | Names reverse-engineered CSS source. |
| helo2804, [Content Scramble System – A Study](https://github.com/helo2804/css_study/blob/master/doc/CSS.odt) | ODT created 2015-05-18; accessed 2026-10-08; §§2.2–2.6, 2.10–2.11, 3.1–3.4, 4.1–4.7, figures 7–20 | Names Derek Fawcus and libdvdcss. BSD-2-Clause notice: `tools/css/STUDY-LICENSE.txt`. |
| Wikipedia, [Content Scramble System](https://en.wikipedia.org/wiki/Content_Scramble_System) | Accessed 2026-10-08; authentication and key hierarchy | Secondary overview; cipher code and tables derive from the other documents. |
| T10, [MMC-4](https://13thmonkey.org/documentation/SCSI/mmc4r05.pdf) | T10/1545-D r5, 2004-11-17; §§6.27.2, 6.27.3.2–3, 6.33.2–3, 6.40.2–3; tables 369–370, 380–381, 470–480, 529–533 | Published command specification. |
| T10, SPC-3 | INCITS 408-2005; T10/1416-D r23, 2005-05-04; §§4.5.3, 4.5.6 | Existing sense-data contract. |

Study §§2.10–2.11 substitutes for the unavailable *DVD Specifications for
Read-Only Disc, Part 3: Video Specifications*: DVD pack scrambling is at
`0x14`, five salt bytes at `0x54`, and payload at `0x80..0x800`. Its 2048-byte
disc-key block has 408 player slots plus verification, each five bytes, with
three unused bytes. Stevenson calls these 409 player slots. A candidate key
must decrypt verification slot zero to itself.

## Derivation

Study §§4.1–4.2 defines the 17-bit and 25-bit registers and carry. Eight
transitions form a byte; 17-bit feedback reaches tap 2 after three clocks,
and 25-bit feedback has no dependency within eight clocks. Inversion depends
on the operation; addition includes carry. Mangling follows Stevenson §3 and
Study §4.3. The forced register bit is zero-based bit 3, from Study §4.2 and
Touretzky's addition of 8; Stevenson labels it bit 4.

Authentication uses six simultaneous rounds (Study §4.6). Each byte uses
its preceding input neighbour in that round. The drive rejects the printed
single-byte `c1` interpretation for the two D substitutions; applying D to
all five bytes is an inference checked by `css_auth` with three nonces.
Nonce and key bytes keep the Study/MMC vector order. Bus obfuscation uses
`bus[i % 5]` for disc-key blocks and `bus[i]` for title keys (Study §3.3).

A GF(2) subset transform of Study §4.7 supplies Boolean polynomial coefficients
for compile-time substitutions. Fixtures use independent nibble factors,
bit-array registers, simultaneous equations, and forward encryption;
the generator imports no production files, coefficients, or algorithms.

## Key supply

Keys are ten hexadecimal digits in cipher byte order. Host playback reads:

| Variable | Value |
| --- | --- |
| `DVD_P4_CSS_TITLE_KEYS` | Comma-separated `START-END:KEY` intervals; absolute disc LBAs, inclusive START and exclusive END. Synthetic example: `200-203:123456789a`. |
| `DVD_P4_CSS_DISC_KEY` | One clear disc key, checked against slot zero. |
| `DVD_P4_CSS_PLAYER_KEY` | One player key used to obtain and verify the disc key. |

Title intervals take priority, then a verified disc key, then a player key.
Invalid configuration fails before playback; range insertion is atomic.
Logs and Debug omit keys. The portable primitive accepts a player-key slice;
playback configuration accepts one key.

P4 reads these variables at build time through `option_env!`; changes need a
firmware rebuild, and keys become part of the image. Host runtime variables
configure host decoding. The proxy carries existing MMC requests.

Encrypted ISOs require title-key intervals; their 2048-byte user sectors
omit lead-in disc keys and physical title-key metadata. Key recovery, built-in
player keys, credential discovery, extraction, and drive firmware/region changes are
unsupported.

## Reads and authentication

Host and P4 decrypt block reads before demuxing for menus, seeks, and pre-roll.
Clear packs and non-pack sectors stay clear. Discard failed reads. CSS has no
integrity tag; command success and cleared flags cannot verify a supplied key.

A locked read (`6f/03`) permits one authentication attempt and read retry.
Commands have 5000 ms deadlines; KEY1 checks up to 32 variants. Each exchange
allocates its own AGID and attempts release on success or failure. Release
starts only after allocation. Its error is returned unless the operation failed.

Disc-key acquisition reads the block, checks ASF, and releases AGID. Title
acquisition reads its key after KEY2 in a separate exchange (Study §§3.1–3.2;
MMC-4 §6.33.3.4). The checked drive ends bus-key state after READ DISC STRUCTURE
or one title-key response. Initial acquisition needs at most two exchanges;
later keys need one. A fixed public nonce serves compatibility. Sense codes
`6f/00..02` report authentication failure, `6f/04..05` region failure; other
errors retain raw sense data. Unknown protection modes fail. P4 authentication,
region, and key failures stop without media retries.

Supplied intervals and single-sector keys each hold up to 64 entries; a full
single-sector cache clears. Each VMG scope 0 or VTS scope 1–99 registers up
to nine non-overlapping VOB extents. A scope key applies only inside those
extents and generation; other sectors acquire individual keys. Study §2.11
reports constant VMG/VTS keys, checked locally across menu/title extents;
MMC specifies acquisition by LBA.

Generation changes, resets, unit attention, or uncertain transport clear
keys, supplied intervals, and extents; player credentials remain. Host reopens
the source before reusing IFO extents. P4 retains keys across route borrows in
its session. Restore requires the same generation and capacity. External
resets must update `MmcTransport::css_media_generation` or call `invalidate_css`;
the default generation is zero. Supply disc/title keys again after invalidation.

First-play uses IFO permissions, plus copyright/RPC permissions for a drive.
RPC-2 needs a set, compatible region; RPC-1 permits player choice. Prefer region
1, then the lowest permitted. SPRM 20 uses enabled bits, inverse to MMC masks.
An empty intersection fails; drive region and allowance stay intact. Sources:
MMC-4 r5 §§6.27.3.2, 6.33.3.6, tables 478–480; DVDInfo *IFO VMG* and *System
parameters*, accessed 2026-10-09, in [DVD navigation](DVD_NAVIGATION.md).

## Reproducible checks

Python 3.10+ and its standard library generate independent synthetic fixtures:

```sh
python3 tools/css/generate.py
python3 tools/css/generate.py --check
cargo test -p dvd-p4-css -p dvd-p4-mmc --locked
cargo run -p dvd-p4-css --release --locked --example throughput
```

Fixtures cover authentication variants, mangling, slot-zero verification,
and sector encryption. MMC mocks cover failure/release, ASF, region state,
response bounds, range seeks, reuse, and generation changes.

Local checks use a selected disc and keys supplied outside Git:

```sh
cargo run -p dvd-p4-host --release --locked --example css_hardware -- DEVICE FIRST_LBA SECTORS
cargo run -p dvd-p4-linux-scsi --release --locked --example css_auth -- /dev/sr0
cargo run -p dvd-p4-linux-scsi --release --locked --example css_auth -- /dev/sr0 PLAYER_KEY_FILE
```

`css_auth` tests three nonces. A key file adds disc verification and initial,
forward, and backward VOB reads with 16-sector pre-roll. It accepts five-byte
hexadecimal keys and spaces, up to 512 keys and 65536 bytes. The contiguous UDF
profile selects menus and the first three nonempty `VTS_nn_1.VOB` files.

For sector comparison, set `DVDCSS_CACHE=off` and
`DVD_P4_CSS_ORACLE_LIB` to a prebuilt libdvdcss. Its [public API](https://videolan.videolan.me/libdvdcss/dvdcss_8h.html)
v1.6.0 (accessed 2026-10-08) supplies open/seek/read/close interfaces only.

```sh
DVDCSS_CACHE=off DVD_P4_CSS_ORACLE_LIB=/path/to/libdvdcss.so.2 cargo run -p dvd-p4-linux-scsi --release --locked --example css_supply -- /dev/sr0 PLAYER_KEY_FILE VTS_01_1.VOB OUTPUT
```

`css_supply` compares one VOB extent in 32-sector windows; mismatch stops it.
Success creates a new mode-`0600` OUTPUT with one `START-END:KEY` interval.
Load it through a private launcher; keep a player key for locked reads.
Recheck after disc changes; coverage applies to that extent.

Run the P4 scalar benchmark from `platform/esp32p4`:

```sh
cargo run --release --locked --features playback-proxy,css-benchmark
```

It checks 1000 synthetic sectors at 400 MHz. Rev-3.1 measures about
118,213 cycles per sector, or 6.93 MB/s. Drive, USB, PSRAM, demux, and
decode need separate checks. [Testing](TESTING.md) defines playback checks.
