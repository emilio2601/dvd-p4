#!/usr/bin/env python3
"""Independent DVDInfo DSI reference-address fixtures; Python 3.10+."""
import argparse
from pathlib import Path

OUTPUT = Path(__file__).resolve().parents[2] / "testdata/generated/nav/stills.bin"


def fixture():
    result = bytearray()
    for base, end, refs in [(100, 10, (4, 0, 0)), (200, 10, (4, 7, 9)),
                            (300, 10, (0, 0, 0)), (400, 10, (11, 0, 0)),
                            (500, 10, (7, 4, 9)), (0xfffffffe, 10, (4, 0, 0))]:
        sector = bytearray(2048)
        sector[0x26:0x2d] = bytes.fromhex("000001bf03d400")
        sector[0x400:0x407] = bytes.fromhex("000001bf03fa01")
        for offset, number in [(0x2d, base), (0x40b, base), (0x40f, end),
                               (0x413, refs[0]), (0x417, refs[1]), (0x41b, refs[2])]:
            sector[offset:offset + 4] = number.to_bytes(4, "big")
        sector[0x41f:0x421] = bytes.fromhex("0001")
        sector[0x422] = 1
        result.extend(sector)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    data = fixture()
    if args.check:
        if OUTPUT.read_bytes() != data:
            raise SystemExit("still fixture differs; regenerate it")
    else:
        OUTPUT.parent.mkdir(parents=True, exist_ok=True)
        OUTPUT.write_bytes(data)


if __name__ == "__main__":
    main()
