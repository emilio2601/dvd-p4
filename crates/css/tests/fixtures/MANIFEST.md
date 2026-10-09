# Synthetic CSS fixtures

These files are project-generated synthetic data. They contain no commercial
media, decoded commercial media, or extracted player keys.

Generator: `tools/css/generate.py`.
Required tool: Python 3.10 or later, standard library only.
Generation command, from the repository root:
`python3 tools/css/generate.py`.
Verification command: `python3 tools/css/generate.py --check`.
The CSS test suite runs this verification command.

The generator independently implements the document equations with bit-array
registers, nibble factors, forward encryption, and simultaneous input-neighbor rounds. It does
not read or import production tables or algorithms. `docs/CSS.md` records
reference revisions, sections, source lineage, and license notices.

| File | Input | Expected use |
| --- | --- | --- |
| `auth.bin` | 32 deterministic ten-byte nonces; three authentication types | 96 variant results |
| `keys.bin` | 32 deterministic player, disc, and title key sets | Disc-key and title-key decryption |
| `disc.bin` | Synthetic player key `a1b2c3d4e5`; synthetic disc key `1928374655` | Slot 213 and slot-zero verification |
| `exchange.bin` | Host nonce 0–9; drive nonce 10–19; variant 7; synthetic title key `123456789a` | Independent MMC mock responses |
| `sector.css` | Synthetic title key `123456789a`; arbitrary byte payload | Full-sector descrambling; all 256 substitution inputs |
| `sector.clear` | Same synthetic sector before encryption | Expected descrambler output and video PES payload |

The pack and PES headers follow ISO/IEC 13818-1:2000, §§2.4.3.2 and
2.4.3.6. The synthetic payload is not a coded video picture. These fixtures
verify the cipher and demux boundary. They are not a playable movie.
