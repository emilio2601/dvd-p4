#!/usr/bin/env python3
"""Write small DTS Core syntax fixtures from ETSI TS 102 114 V1.4.1."""

from pathlib import Path


class Bits:
    def __init__(self) -> None:
        self.data = bytearray(96)
        self.offset = 0

    def write(self, value: int, width: int) -> None:
        assert 0 <= value < 1 << width
        for bit in range(width - 1, -1, -1):
            self.data[self.offset // 8] |= ((value >> bit) & 1) << (7 - self.offset % 8)
            self.offset += 1


PRIMARY_COUNTS = (1, 2, 2, 2, 2, 3, 3, 4, 4, 5, 6, 6, 6, 7, 8, 8)


def frame(kind: str, arrangement: int | None = None, impulse: int | None = None) -> bytes:
    bits = Bits()
    vq = kind in ("vq", "huffman", "joint", "sumdiff", "impulse", "front-sumdiff", "surround-sumdiff")
    joint = kind == "joint"
    huffman = kind == "huffman"
    channels = PRIMARY_COUNTS[arrangement] if arrangement is not None else (2 if vq else 1)
    active = [3, 2] if joint else [2] * channels
    if impulse is not None:
        vq_start = [1 if channel == impulse else 2 for channel in range(channels)]
    else:
        vq_start = [2, 2] if joint else ([1] * channels if vq else [2] * channels)
    # ETSI V1.4.1, 5.3.1, Table 5-1. FSIZE is one less than byte length.
    for value, width in [
        (0x7FFE8001, 32),
        (0 if kind == "termination" else 1, 1),
        (4 if kind == "termination" else 31, 5),
        (0, 1),
        (5 if kind == "termination" else 7, 7),
        (95, 14),
        (arrangement if arrangement is not None else (3 if kind == "sumdiff" else (2 if vq else 0)), 6),
        (13, 4),
        (0, 5),
        (0, 1),
        (0, 1),
        (0, 1),
        (0, 1),
        (0, 1),
        (0, 3),
        (0, 1),
        (0, 1),
        (0, 2),
        (0, 1),
        (0, 1),
        (7, 4),
        (0, 2),
        (0, 3),
        (1 if kind == "front-sumdiff" else 0, 1),
        (1 if kind == "surround-sumdiff" else 0, 1),
        (0, 4),
    ]:
        bits.write(value, width)

    # ETSI V1.4.1, 5.3.2, Table 5-21. All bands have zero bit allocation.
    bits.write(0, 4)  # One subframe.
    bits.write(channels - 1, 3)
    for count in active:
        bits.write(count - 2, 5)
    for start in vq_start:
        bits.write(start - 1, 5)
    for channel in range(channels):
        bits.write(1 if joint and channel == 1 else 0, 3)
    for _ in range(channels):
        bits.write(0, 2)  # Transient codebook.
    for _ in range(channels):
        bits.write(0 if huffman else 5, 3)
    for _ in range(channels):
        bits.write(5, 3)  # Direct four-bit allocation.
    for quantizer in range(1, 11):
        selector, width = (1, 1) if quantizer == 1 else ((3, 2) if quantizer <= 5 else (7, 3))
        for _ in range(channels):
            bits.write(selector, width)

    # ETSI V1.4.1, 5.4.1, Table 5-28.
    bits.write(0, 2)  # One subsubframe.
    bits.write(6 if kind == "termination" else 0, 3)  # Partial final group.
    for _ in range(sum(active)):
        bits.write(0, 1)  # Prediction mode.
    for count in vq_start:
        for _ in range(count):
            bits.write(0, 4)  # Bit allocation.
    if vq:
        for channel in range(channels):
            for _ in range(vq_start[channel], active[channel]):
                if huffman:
                    bits.write(15073, 14)  # SA129 difference +40, D.5.12.
                else:
                    bits.write(40, 6)
    if joint:
        bits.write(0, 3)  # Joint scale codebook SA129.
        bits.write(4, 5)  # Difference +5, joint scale index 69.

    # ETSI V1.4.1, 5.5, Table 5-29.
    if vq:
        for channel in range(channels):
            for _ in range(vq_start[channel], active[channel]):
                bits.write(1, 10)  # High-frequency vector one.
    bits.write(0xFFFF, 16)
    assert bits.offset <= len(bits.data) * 8
    return bytes(bits.data)


def main() -> None:
    root = Path(__file__).resolve().parents[2]
    output = root / "testdata" / "dts"
    for kind, name in [
        ("vq", "vq-stereo.dts"),
        ("huffman", "vq-huffman-stereo.dts"),
        ("joint", "joint-stereo.dts"),
        ("sumdiff", "sumdiff-stereo.dts"),
        ("front-sumdiff", "front-sumdiff-stereo.dts"),
        ("surround-sumdiff", "surround-sumdiff-quad.dts"),
        ("termination", "termination-mono.dts"),
    ]:
        (output / name).write_bytes(frame(kind, 8 if kind == "surround-sumdiff" else None))
    (output / "channel-modes.dts").write_bytes(
        b"".join(frame("mode", arrangement) for arrangement in range(16))
    )
    (output / "channel-impulses.dts").write_bytes(
        b"".join(
            frame("impulse", arrangement, channel)
            for arrangement, count in enumerate(PRIMARY_COUNTS)
            for channel in range(count)
        )
    )


if __name__ == "__main__":
    main()
