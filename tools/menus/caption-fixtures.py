#!/usr/bin/env python3
"""Generate independent caption wrappers and MPEG timing headers.

Inputs: McPoodle theneitherworld wrapper table; H.262 (02/2000) 6.2.2.6,
6.2.3, 6.3.10, 6.3.12, 7.12. No production imports, tables, or algorithms.
The elementary fixture contains syntax headers, not decodable pictures.
Python 3.10 or later; run from the repository root.
"""
import argparse
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2] / "testdata/generated/captions"


def bits(fields):
    text = "".join(f"{value:0{width}b}" for value, width in fields)
    text += "0" * (-len(text) % 8)
    return int(text, 2).to_bytes(len(text) // 8, "big")


def picture(reference, repeat, top):
    header = bits([(reference, 10), (1, 3), (65535, 16), (0, 1)])
    coding = bits([(8, 4), (65535, 16), (0, 2), (3, 2),
                   (top, 1), (1, 1), (0, 1), (0, 1), (0, 1), (0, 1),
                   (repeat, 1), (1, 1), (1, 1), (0, 1)])
    return b"\0\0\1\0" + header + b"\0\0\1\xb5" + coding + b"\0\0\1\1\x80"


def fixtures():
    # Literal attributes and field records. No count is derived from attributes.
    first = bytes.fromhex(
        "434301f88a ff9429 ff9429 ffc849 ffc24f ff9420 "
        "ff942c ffd94f ff8080 ff942f ffc74f 00000000")
    second = bytes.fromhex(
        "434301f885 ff942c ff942c ff9429 ff8080 ffd3d9 00000000")
    ordinary = bytes.fromhex("434301f884 ff9429 fe8080 ffc849 fe8080")
    reverse = bytes.fromhex("434301f802 fe9429 ffc849 0000")
    single = bytes.fromhex("434301f881 ff9429")
    maximum = bytes.fromhex("434301f8bf") + bytes.fromhex("ff8080") * 63
    stream = bytearray(b"\0\0\1\xb8\0\x08\0\x40\0\0\1\xb2" + first)
    # Coded order 0,3,1,2; display cadence 3,2,3,2 fields.
    offsets = []
    for reference, repeat, top in [(0, 1, 1), (3, 0, 1), (1, 0, 0), (2, 1, 0)]:
        offsets.append((reference, len(stream) + 4))
        stream += picture(reference, repeat, top)
    stream += b"\0\0\1\xb8\0\x08\0\x40\0\0\1\xb2" + second
    for reference, repeat, top in [(0, 0, 1), (1, 1, 1)]:
        offsets.append((reference, len(stream) + 4))
        stream += picture(reference, repeat, top)
    stream += b"\0\0\1\xb7"
    # Expected source positions come from fixture construction, not a parser.
    positions = "\n".join(f"{reference} {offset}" for reference, offset in offsets) + "\n"
    return {"telecine.m2v": bytes(stream), "positions.txt": positions.encode(),
            "ordinary.bin": ordinary, "reverse.bin": reverse,
            "extra.bin": second, "single.bin": single, "maximum.bin": maximum}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    for name, data in fixtures().items():
        path = ROOT / name
        if args.check:
            if path.read_bytes() != data:
                raise SystemExit(f"caption fixture differs: {name}")
        else:
            ROOT.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)


if __name__ == "__main__":
    main()
