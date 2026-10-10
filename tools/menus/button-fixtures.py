#!/usr/bin/env python3
"""Build project-owned numeric menu NAV packets without production imports.

Sources: DVDInfo PCI/HLI and VM syntax; Apple DVD Studio Pro 4.1 pp.248/329.
See docs/DVD_NAVIGATION.md. Python 3.10 or later; no external tools.
"""
import argparse
from pathlib import Path

OUTPUT = Path(__file__).resolve().parents[2] / "testdata/generated/nav/buttons.bin"


def fixture():
    output = bytearray()
    for lba, (offset, count, groups) in enumerate([(5, 6, 2), (10, 6, 2), (255, 6, 2), (255, 36, 1)], 1):
        sector = bytearray(2048)
        sector[0x26:0x2d] = bytes.fromhex("000001bf03d400")
        sector[0x400:0x407] = bytes.fromhex("000001bf03fa01")
        pci = memoryview(sector)[0x2d:0x400]
        pci[:4] = lba.to_bytes(4, "big")
        pci[0x10:0x14] = (90000).to_bytes(4, "big")
        pci[0x61] = 1
        pci[0x66:0x6a] = bytes.fromhex("ffffffff")
        pci[0x6a:0x6e] = bytes.fromhex("ffffffff")
        pci[0x6e:0x70] = (0x2120 if groups == 2 else 0x1100).to_bytes(2, "big")
        pci[0x70:0x73] = bytes([offset, count, count])
        pci[0x74] = 2
        for group in range(groups):
            for index in range(count):
                local = index + 1
                at = 0x8e + (group * (36 // groups) + index) * 18
                x = index * 16
                y = 50 + group * 10
                pci[at:at + 3] = ((1 << 22) | (x << 12) | (x + 15)).to_bytes(3, "big")
                pci[at + 3:at + 6] = ((y << 12) | (y + 9)).to_bytes(3, "big")
                pci[at + 6:at + 10] = bytes([local, min(local + 1, count), max(1, local - 1), min(local + 1, count)])
                chapter = (offset + local).to_bytes(2, "big")
                command = bytes([0x30, 5, *chapter, 0, 1, 0, 0])
                if local == 6 and count == 6:
                    command = bytes.fromhex("2001000000001801")
                pci[at + 10:at + 18] = command
        sector[0x40b:0x40f] = lba.to_bytes(4, "big")
        sector[0x40f:0x413] = (1).to_bytes(4, "big")
        sector[0x41f:0x421] = (1).to_bytes(2, "big")
        sector[0x422] = 1
        output.extend(sector)
    return output


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    data = fixture()
    if args.check:
        if OUTPUT.read_bytes() != data:
            raise SystemExit("button fixture differs; regenerate it")
    else:
        OUTPUT.parent.mkdir(parents=True, exist_ok=True)
        OUTPUT.write_bytes(data)


if __name__ == "__main__":
    main()
