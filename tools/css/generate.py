#!/usr/bin/env python3
"""Independent synthetic CSS fixture generator. Python 3.10+, stdlib only.

Inputs: helo2804 Study §§4.1–4.7 (access 2026-10-08), Stevenson §3.
This model uses bit arrays and forward encryption. It does not import the
Rust crate, its tables, or its polynomial/byte-clock implementation.
No commercial data or player keys are inputs.
"""
import argparse
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / 'crates/css/tests/fixtures'

def row(text):
    return bytes.fromhex(text)

# Independent nibble factorization of the document's substitution mappings.
# These small factors are not the production GF(2) coefficients or tables.
A_H = row('33 d3 57 d9 3d dd 59 d7 53 b3 37 b9 5d bd 39 b7')
A_L = row('00 40 08 15 50 10 58 45 0d 4d 05 18 5d 1d 55 48')
A_3 = row('00 c0 c0 cc 0c cc cc c0 c0 00 00 0c cc 0c 0c 00')
A_4 = row('00 c0 c0 c0 00 c0 c0 c0 c0 00 00 00 c0 00 00 00')
A_8 = row('00 00 00 0c 0c 0c 0c 00 00 00 00 0c 0c 0c 0c 00')
B_H = row('c4 14 24 34 04 d4 e4 f4 44 94 a4 b4 84 54 64 74')
B_L = row('00 09 0a 0f 0c 0d 0e 0b 08 01 02 07 04 05 06 03')
C_H = row('c4 44 04 84 cc 4c 0c 8c c8 48 08 88 c0 40 00 80')
C_L = row('00 e0 d0 f0 0a ea da fa 09 e9 d9 f9 0f ef df ff')
D_H = row('00 18 30 28 60 78 50 48 c0 d8 f0 e8 a0 b8 90 88')
D_L = row('00 81 03 82 06 87 05 84 0c 8d 0f 8e 0a 8b 09 88')

def mapping(which, x):
    h, l = divmod(x, 16)
    if which == 'A':
        y = A_H[h] ^ A_L[l]
        if l & 3 == 3:
            y ^= A_3[h]
        if l & 4:
            y ^= A_4[h]
        if l & 8:
            y ^= A_8[h]
        return y
    if which == 'B':
        return B_H[h] ^ B_L[l]
    if which == 'C':
        return C_H[h] ^ C_L[l] ^ (8 if h >= 8 and l & 12 else 0)
    return D_H[h] ^ D_L[l]

INVERSE = {mapping('A', x): x for x in range(256)}
assert len(INVERSE) == 256

def stream(seed, invert, count):
    bits = [[(b >> i) & 1 for i in range(8)] for b in seed]
    a = bits[0] + [1] + bits[1]
    b = bits[2][:3] + [1] + bits[2][3:] + bits[3] + bits[4]
    carry = 0
    output = []
    for _ in range(count):
        value = 0
        for position in range(8):
            fa = a[2] ^ a[16]
            fb = b[12] ^ b[20] ^ b[21] ^ b[24]
            a = [fa] + a[:-1]
            b = [fb] + b[:-1]
            total = (fa ^ invert[0]) + (fb ^ invert[1]) + carry
            value |= (total % 2) << position
            carry = total // 2
        output.append(value)
    return output

def encrypt_key(key, plain, title=False):
    """Solve the mangling network in the forward (encryption) direction."""
    s = stream(key, (0, int(title)), 5)
    t = [INVERSE[plain[0] ^ s[0]]]
    for i in range(1, 5):
        t.append(INVERSE[plain[i] ^ s[i] ^ t[i-1]])
    c = [INVERSE[t[0] ^ s[0] ^ t[4]]]
    for i in range(1, 5):
        c.append(INVERSE[t[i] ^ s[i] ^ c[i-1]])
    return bytes(c)

def auth(kind, v, nonce):
    shuffle = [[1,5,3,0,7,4,2,9,6,8], [7,9,5,2,4,1,6,0,8,3], [5,3,8,6,2,7,9,1,4,0]][kind]
    # Figure 16, expressed as explicit variant translations rather than Rust's bit mapping.
    xlat = [row('00 01 04 05 10 11 14 15 20 21 24 25 30 31 34 35 80 81 84 85 90 91 94 95 a0 a1 a4 a5 b0 b1 b4 b5'),
            row('24 20 34 30 25 21 35 31 a4 a0 b4 b0 a5 a1 b5 b1 04 00 14 10 05 01 15 11 84 80 94 90 85 81 95 91'),
            row('84 a4 94 b4 04 24 14 34 80 a0 90 b0 00 20 10 30 85 a5 95 b5 05 25 15 35 81 a1 91 b1 01 21 11 31')][kind][v]
    t = [nonce[i] for i in shuffle]
    s = stream(bytes(x ^ y for x, y in zip(t[:5], row('f4 10 45 a3 e2'))), (1,1), 30)
    c = t[5:]
    for n in range(6):
        transformed = [mapping('C', mapping('B', c[i] ^ s[5*n+i]) ^ xlat) for i in range(5)]
        # Simultaneous equations use the preceding input byte, not a prefix scan.
        c = [value ^ neighbor for value, neighbor in zip(transformed, [0] + c[:-1])]
        if n in (2,3):
            # Study §4.6's c1 conflicts with drive behavior; all five ci apply.
            c = [mapping('D', value) for value in c]
        if n < 5:
            c[0] ^= c[4]
    return bytes(c)

def encrypt_sector(plain, title):
    encrypted = bytearray(plain)
    encrypted[0x14] |= 0x30
    seed = bytes(title[i] ^ plain[0x54+i] for i in range(5))
    for i, value in enumerate(stream(seed, (1,0), 1920), 128):
        encrypted[i] = INVERSE[plain[i] ^ value]
    return bytes(encrypted)

def fixtures():
    outputs = {}
    vectors = bytearray()
    for case in range(32):
        nonce = bytes((case*19 + i*37) % 256 for i in range(10))
        for kind in range(3):
            vectors += bytes([kind, case]) + nonce + auth(kind,case,nonce)
    outputs['auth.bin'] = vectors
    vectors = bytearray()
    for case in range(32):
        player = bytes((case*31 + i*43) % 256 for i in range(5))
        disc = bytes((case*67 + i*17) % 256 for i in range(5))
        title = bytes((case*13 + i*53) % 256 for i in range(5))
        vectors += player + disc + title + encrypt_key(player,disc) + encrypt_key(disc,title,True)
    outputs['keys.bin'] = vectors
    # One synthetic MPEG-2 pack. The payload covers every byte value repeatedly.
    title = row('12 34 56 78 9a')
    plain = bytearray((i*73+29) % 256 for i in range(2048))
    # ISO/IEC 13818-1:2000 §§2.4.3.2, 2.4.3.6: zero SCR, no stuffing,
    # one video PES with no optional header. The payload is synthetic bytes.
    plain[:14] = row('00 00 01 ba 44 00 04 00 04 01 01 00 03 f8')
    plain[14:23] = row('00 00 01 e0 07 ec 80 00 00')
    encrypted = plain[:]
    encrypted[0x14] |= 0x30
    seed = bytes(title[i] ^ plain[0x54+i] for i in range(5))
    for i, s in enumerate(stream(seed, (1,0), 1920),128):
        encrypted[i] = INVERSE[plain[i] ^ s]
    assert len(set(encrypted[128:])) == 256, 'sector must exercise every substitution input'
    outputs['sector.clear'] = bytes(plain)
    outputs['sector.css'] = bytes(encrypted)
    # Disc-key block with one synthetic player slot and self-encrypted verification slot.
    player, disc = row('a1 b2 c3 d4 e5'), row('19 28 37 46 55')
    block = bytearray(2048)
    block[:5] = encrypt_key(disc,disc)
    block[213*5:214*5] = encrypt_key(player,disc)
    outputs['disc.bin'] = bytes(block)
    # Complete drive exchange, used without production calculations in mock MMC tests.
    nonce = bytes(range(10)); drive_nonce = bytes(range(10,20)); v=7
    k1, k2 = auth(0,v,nonce), auth(1,v,drive_nonce)
    bus = auth(2,v,k1+k2)
    outputs['exchange.bin'] = nonce + drive_nonce + k1 + k2 + bus + encrypt_key(disc,title,True)
    return outputs

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--check', action='store_true')
    parser.add_argument('--encrypt-iso', nargs=2, metavar=('INPUT', 'OUTPUT'), type=Path,
                        help='Encrypt video PES sectors in a project-generated ISO with a synthetic key')
    args = parser.parse_args()
    if args.encrypt_iso:
        if args.check:
            parser.error('--check and --encrypt-iso are separate operations')
        source, destination = args.encrypt_iso
        data = bytearray(source.read_bytes())
        if len(data) % 2048:
            parser.error('ISO length is not a whole number of sectors')
        count = 0
        for offset in range(0, len(data), 2048):
            sector = data[offset:offset+2048]
            if sector[:4] == row('00 00 01 ba') and sector[14:18] == row('00 00 01 e0'):
                if sector[20] & 0x30:
                    parser.error('input already has scrambled video')
                data[offset:offset+2048] = encrypt_sector(sector, row('12 34 56 78 9a'))
                count += 1
        if count == 0:
            parser.error('input contains no sector-aligned video PES')
        with destination.open('xb') as output:
            output.write(data)
        print(f'encrypted_video_sectors={count} synthetic_range=0-{len(data)//2048}:123456789a')
        return
    outputs = fixtures()
    if args.check:
        for name, data in outputs.items():
            assert (OUT / name).read_bytes() == data, f'stale fixture: {name}'
        print(f'{len(outputs)} synthetic fixtures match')
    else:
        OUT.mkdir(parents=True, exist_ok=True)
        for name,data in outputs.items():
            (OUT / name).write_bytes(data)

if __name__ == '__main__':
    main()
