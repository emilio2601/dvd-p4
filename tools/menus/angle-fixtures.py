#!/usr/bin/env python3
"""Build literal synthetic DSI units; import no production code or tables.

Source: DVDInfo DSI Packet Layout, SML_PBI and DSI_GI, access 2026-10-09.
Run from the repository root with Python 3.10 or later.
"""
import argparse
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUTPUT = ROOT / "testdata/generated/nav/angle1.bin"


def fixture():
    # NAV LBA, VOB id, end offset, flags, unit end, next unit, cell id.
    records = [
        (10, 2, 1, 0x6000, 3, 10, 1),
        (12, 2, 1, 0x5000, 1, 8, 1),
        (14, 3, 1, 0x7000, 1, 8, 1),
        (16, 4, 3, 0x7000, 3, 0xFFFFFFFF, 1),
        (20, 2, 1, 0x7000, 1, 4, 1),
        (22, 3, 1, 0x7000, 1, 0xFFFFFFFF, 1),
        (24, 2, 1, 0x6000, 3, 0xFFFFFFFF, 1),
        (26, 2, 1, 0x5000, 1, 0xFFFFFFFF, 2),
    ]
    result = bytearray(28 * 2048)
    for lba, vob, end, flags, unit_end, next_unit, cell in records:
        block = bytearray(2048)
        block[0x26:0x2D] = bytes.fromhex("000001bf03d400")
        block[0x400:0x407] = bytes.fromhex("000001bf03fa01")
        for at, value, length in [
            (0x2D, lba, 4), (0x40B, lba, 4), (0x40F, end, 4),
            (0x41F, vob, 2), (0x427, flags, 2),
            (0x429, unit_end, 4), (0x42D, next_unit, 4),
        ]:
            block[at:at + length] = value.to_bytes(length, "big")
        block[0x422] = cell
        result[lba * 2048:(lba + 1) * 2048] = block
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    data = fixture()
    if args.check:
        if OUTPUT.read_bytes() != data:
            raise SystemExit("angle fixture differs; regenerate it")
    else:
        OUTPUT.parent.mkdir(parents=True, exist_ok=True)
        OUTPUT.write_bytes(data)


if __name__ == "__main__":
    main()
