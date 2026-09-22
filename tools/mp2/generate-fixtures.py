#!/usr/bin/env python3
"""Make project-owned MP2 streams; use FFmpeg only as a binary oracle.

Manual frame syntax: ISO/IEC 11172-3:1993, 2.4.1.6, Tables B.2 and B.4.
This writer imports no production code or tables. It does not synthesize PCM.
"""
import hashlib
import json
import math
from pathlib import Path
import struct
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "testdata/mp2"


def digest(data):
    return hashlib.sha256(data).hexdigest()


def run(args):
    result = subprocess.run(args, check=True, capture_output=True)
    return {"command": args, "exit_code": result.returncode,
            "stderr": result.stderr.decode().strip()}


class Writer:
    def __init__(self):
        self.bits = []

    def put(self, value, count):
        assert 0 <= value < 1 << count
        self.bits.extend(int(x) for x in f"{value:0{count}b}")

    def finish(self, size):
        assert len(self.bits) <= size * 8
        self.bits.extend([0] * (size * 8 - len(self.bits)))
        return bytes(sum(self.bits[i + j] << (7 - j) for j in range(8))
                     for i in range(0, len(self.bits), 8))


def crc_remainder(bits):
    # Independent polynomial long division. Append 16 zero coefficients.
    # An all-ones initial register is equivalent to inverting the first 16 bits.
    polynomial = bits[:] + [0] * 16
    for i in range(16):
        polynomial[i] ^= 1
    for i in range(len(bits)):
        if polynomial[i]:
            for power in [0, 1, 14, 16]:
                polynomial[i + power] ^= 1
    return sum(bit << (15 - i) for i, bit in enumerate(polynomial[-16:]))


def manual_frame(band, allocation, levels, width, *, mode=3, extension=0,
                 selection=0, crc=True, rate32=False, zero=False):
    # 192 kbit/s: mono table B.2a (48k); stereo table B.2b (32k).
    channels = 1 if mode == 3 else 2
    limit = 30 if rate32 else 27
    bound = min(4 * (extension + 1), limit) if mode == 1 else limit
    writer = Writer()
    writer.put(0xfffc if crc else 0xfffd, 16)
    writer.put(0xa8 if rate32 else 0xa4, 8)
    writer.put(mode * 64 + extension * 16, 8)
    if crc:
        writer.put(0, 16)
    side_start = len(writer.bits)
    for sb in range(limit):
        # Independently written bit widths from Tables B.2a/b.
        nbits = 4 if sb <= 10 else (3 if sb <= 22 else 2)
        for _ in range(channels if sb < bound else 1):
            writer.put(allocation if sb == band and not zero else 0, nbits)
    if not zero:
        for ch in range(channels):
            writer.put(selection if ch == 0 else 3 - selection, 2)
    side_end = len(writer.bits)
    if not zero:
        for ch in range(channels):
            pattern = selection if ch == 0 else 3 - selection
            indices = {0: [12, 15, 18], 1: [12, 18], 2: [12], 3: [12, 18]}[pattern]
            for index in indices:
                writer.put(index + ch * 3, 6)
        for triplet in range(12):
            for ch in range(channels if band < bound else 1):
                codes = [(triplet * 5 + j * 3 + ch) % levels for j in range(3)]
                if levels in [3, 5, 9]:
                    writer.put(codes[0] + levels * codes[1] + levels * levels * codes[2], width)
                else:
                    for code in codes:
                        writer.put(code, width)
    if crc:
        checksum = crc_remainder(writer.bits[16:32] + writer.bits[side_start:side_end])
        writer.bits[32:48] = [int(x) for x in f"{checksum:016b}"]
    return writer.finish(864 if rate32 else 576), side_end


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    version = subprocess.check_output(["ffmpeg", "-version"], text=True)
    manifest = {"oracle": version, "sources": [], "manual": []}
    with tempfile.TemporaryDirectory(prefix="dvd-p4-mp2-") as directory:
        temp = Path(directory)
        # Exercise all four MPEG-1 allocation tables and padding at 44.1 kHz.
        cases = [("mono48", 48000, 1, 96), ("stereo48", 48000, 2, 192),
                 ("stereo44", 44100, 2, 256), ("mono32", 32000, 1, 48),
                 ("low48", 48000, 2, 64), ("medium44", 44100, 2, 128),
                 ("silence", 48000, 2, 384)]
        for name, rate, channels, bitrate in cases:
            pcm = bytearray()
            state = 712367
            for sample in range(1152 * 5):
                for channel in range(channels):
                    state = (1664525 * state + 1013904223) & 0xffffffff
                    noise = (state / 4294967296.0 - 0.5) * 0.1
                    value = (0.22 * math.sin(2 * math.pi * (431 + channel * 677) * sample / rate)
                             + 0.08 * math.sin(2 * math.pi * 9713 * sample / rate) + noise)
                    if sample % 997 == 0:
                        value += 0.3
                    pcm.extend(struct.pack("<h", 0 if name == "silence" else round(value * 32767)))
            source = temp / f"{name}.s16"
            source.write_bytes(pcm)
            encoded = OUT / f"{name}.mp2"
            command = ["ffmpeg", "-y", "-v", "error", "-f", "s16le", "-ar", str(rate),
                       "-ac", str(channels), "-i", str(source), "-c:a", "mp2", "-b:a",
                       f"{bitrate}k", "-f", "mp2", str(encoded)]
            record = {"name": name, "kind": "tool-generated", "sample_rate": rate,
                      "channels": channels, "source_sha256": digest(pcm), "encode": run(command)}
            manifest["sources"].append(record)
        # Every quantizer class, all four scale-factor reuse patterns, CRC,
        # highest subbands, and joint-stereo boundaries use manual syntax.
        # Pairs below are selected from the published standard, not production.
        quantizers = [(0, 1, 3, 5), (3, 2, 5, 7), (0, 2, 7, 3), (3, 4, 9, 10)]
        quantizers += [(0, bits - 1, (1 << bits) - 1, bits) for bits in range(4, 17)]
        frames = []
        for index, (band, code, levels, width) in enumerate(quantizers):
            frame, side_end = manual_frame(band, code, levels, width, selection=index % 4)
            frames.append(frame)
            manifest["manual"].append({"name": "quantizers", "frame": index, "band": band,
                "allocation": code, "levels": levels, "bits": width, "side_end_bit": side_end})
        # Silence after active input checks synthesis history across frames.
        frames.append(manual_frame(0, 0, 3, 5, zero=True)[0])
        (OUT / "quantizers.mp2").write_bytes(b"".join(frames))
        for name, mode, rate32, band, code, levels, width in [
            ("joint", 1, False, 24, 3, 65535, 16),
            ("joint32", 1, True, 29, 3, 65535, 16),
            ("dual", 2, False, 3, 4, 9, 10),
        ]:
            frames = [manual_frame(band, code, levels, width, mode=mode, extension=i,
                                   selection=i, rate32=rate32)[0] for i in range(4)]
            (OUT / f"{name}.mp2").write_bytes(b"".join(frames))
            manifest["manual"].append({"name": name, "mode": mode, "rate32": rate32,
                                      "band": band, "allocation": code, "levels": levels})
        for name in ["quantizers", "joint", "joint32", "dual"]:
            manifest["sources"].append({"name": name, "kind": "manual",
                "writer": "tools/mp2/generate-fixtures.py", "specification":
                "ISO/IEC 11172-3:1993, 2.4.1.6, 2.4.3.1, Tables B.2/B.4/B.5"})
        for record in manifest["sources"]:
            name = record["name"]
            encoded = OUT / f"{name}.mp2"
            reference = OUT / f"{name}.f32"
            command = ["ffmpeg", "-y", "-v", "error", "-c:a", "mp2float", "-i", str(encoded),
                       "-f", "f32le", "-c:a", "pcm_f32le", str(reference)]
            record.update({"input_sha256": digest(encoded.read_bytes()), "decode": run(command),
                           "reference_sha256": digest(reference.read_bytes()),
                           "reference_values": reference.stat().st_size // 4})
    manifest["writer_sha256"] = digest(Path(__file__).read_bytes())
    (OUT / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")


if __name__ == "__main__":
    main()
