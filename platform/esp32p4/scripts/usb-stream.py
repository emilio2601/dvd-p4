#!/usr/bin/env python3
"""Stream an MPEG-2 video elementary stream to DVD-P4 over native USB."""

from __future__ import annotations

import argparse
import math
import os
import select
import sys
import termios
import time
import tty
from pathlib import Path

def write_all(fd: int, data: bytes) -> None:
    offset = 0
    while offset < len(data):
        try:
            written = os.write(fd, data[offset:])
        except BlockingIOError:
            select.select([], [fd], [], 1.0)
            continue
        if written == 0:
            raise OSError("USB serial port accepted a zero-length write")
        offset += written


def read_available(fd: int, timeout: float, buffered: bytearray) -> None:
    readable, _, _ = select.select([fd], [], [], timeout)
    if not readable:
        return
    try:
        chunk = os.read(fd, 4096)
    except BlockingIOError:
        return
    if chunk:
        buffered.extend(chunk)
    if len(buffered) > 64 * 1024:
        raise ValueError("USB protocol response exceeded 64 KiB")


def pop_line(buffered: bytearray) -> bytes | None:
    line_end = buffered.find(b"\n")
    if line_end < 0:
        return None
    line = bytes(buffered[:line_end]).rstrip(b"\r")
    del buffered[: line_end + 1]
    return line


def wait_for_prefix(
    fd: int, prefix: bytes, timeout: float, buffered: bytearray
) -> bytes:
    deadline = time.monotonic() + timeout
    while True:
        while (line := pop_line(buffered)) is not None:
            if line.startswith(prefix):
                return line
            if line.startswith(b"DVDP4-ERR/"):
                raise RuntimeError(line.decode("ascii", errors="replace"))
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError(f"timed out waiting for {prefix!r}")
        read_available(fd, remaining, buffered)


def synchronize(fd: int, timeout: float, buffered: bytearray) -> None:
    deadline = time.monotonic() + timeout
    while True:
        write_all(fd, b"DVDP4-PING/2\n")
        attempt_deadline = min(deadline, time.monotonic() + 0.5)
        while time.monotonic() < attempt_deadline:
            while (line := pop_line(buffered)) is not None:
                if line == b"DVDP4-PONG/2":
                    return
            read_available(fd, attempt_deadline - time.monotonic(), buffered)
        if time.monotonic() >= deadline:
            raise TimeoutError("timed out synchronizing with DVD-P4 USB firmware")


def parse_fields(line: bytes, prefix: bytes) -> dict[str, str]:
    if not line.startswith(prefix):
        raise ValueError(f"unexpected protocol response: {line!r}")
    try:
        words = line[len(prefix) :].decode("ascii").split()
    except UnicodeDecodeError as error:
        raise ValueError("USB protocol response is not ASCII") from error
    fields: dict[str, str] = {}
    for word in words:
        if "=" not in word:
            raise ValueError(f"invalid response field: {word!r}")
        key, value = word.split("=", 1)
        if key in fields:
            raise ValueError(f"duplicate response field: {key}")
        fields[key] = value
    return fields


def require_int(fields: dict[str, str], name: str, base: int = 10) -> int:
    try:
        return int(fields[name], base)
    except KeyError as error:
        raise ValueError(f"response lacks {name}") from error
    except ValueError as error:
        raise ValueError(f"response has invalid {name}") from error


def validate_result(
    line: bytes,
    *,
    expected_bytes: int,
    expected_frames: int | None,
    expected_checksum: int | None,
    minimum_fps: float | None,
) -> None:
    fields = parse_fields(line, b"DVDP4-OK/2")
    received = require_int(fields, "bytes")
    frames = require_int(fields, "frames")
    try:
        fps = float(fields["fps"])
    except (KeyError, ValueError) as error:
        raise ValueError("response has invalid fps") from error
    if received != expected_bytes:
        raise ValueError(
            f"byte count mismatch: sent {expected_bytes}, ESP received {received}"
        )
    if fields.get("transport") != "usb_crc+byte_count":
        raise ValueError("response lacks the USB transport integrity marker")
    if frames == 0:
        raise ValueError("ESP decoded no frames")
    if expected_frames is not None and frames != expected_frames:
        raise ValueError(
            f"frame count mismatch: expected {expected_frames}, ESP decoded {frames}"
        )
    if expected_checksum is not None:
        checksum = require_int(fields, "checksum", 0)
        if checksum != expected_checksum:
            raise ValueError(
                "output checksum mismatch: "
                f"expected {expected_checksum:#018x}, ESP reported {checksum:#018x}"
            )
    if not math.isfinite(fps) or fps < 0:
        raise ValueError(f"ESP reported invalid fps: {fps}")
    if minimum_fps is not None and fps < minimum_fps:
        raise ValueError(
            f"real-time threshold missed: fps={fps:.3f}, minimum={minimum_fps:.3f}"
        )
    print(line.decode("ascii"))


def validate_benchmark_result(
    line: bytes,
    *,
    expected_bytes: int,
    expected_iterations: int,
    expected_frames: int | None,
    expected_checksum: int | None,
    minimum_fps: float | None,
) -> None:
    fields = parse_fields(line, b"DVDP4-BENCH-OK/1")
    received = require_int(fields, "bytes")
    iterations = require_int(fields, "iterations")
    frames = require_int(fields, "frames_per_iteration")
    try:
        fps = float(fields["fps"])
    except (KeyError, ValueError) as error:
        raise ValueError("benchmark response has invalid fps") from error
    if received != expected_bytes:
        raise ValueError(
            f"byte count mismatch: sent {expected_bytes}, ESP received {received}"
        )
    if iterations != expected_iterations:
        raise ValueError(
            f"iteration mismatch: requested {expected_iterations}, ESP ran {iterations}"
        )
    if frames == 0:
        raise ValueError("ESP benchmark decoded no frames")
    if expected_frames is not None and frames != expected_frames:
        raise ValueError(
            f"frame count mismatch: expected {expected_frames}, ESP decoded {frames}"
        )
    if expected_checksum is not None:
        checksum = require_int(fields, "checksum", 0)
        if checksum != expected_checksum:
            raise ValueError(
                "output checksum mismatch: "
                f"expected {expected_checksum:#018x}, ESP reported {checksum:#018x}"
            )
    if not math.isfinite(fps) or fps <= 0:
        raise ValueError(f"ESP reported invalid benchmark fps: {fps}")
    if minimum_fps is not None and fps < minimum_fps:
        raise ValueError(
            f"real-time threshold missed: fps={fps:.3f}, minimum={minimum_fps:.3f}"
        )
    print(line.decode("ascii"))


def stream_file(fd: int, path: Path, chunk_size: int) -> float:
    started = time.monotonic()
    with path.open("rb") as source:
        while chunk := source.read(chunk_size):
            write_all(fd, chunk)
    return max(time.monotonic() - started, sys.float_info.epsilon)


def fnv1a64(path: Path, chunk_size: int) -> int:
    digest = 0xCBF29CE484222325
    with path.open("rb") as source:
        while chunk := source.read(chunk_size):
            for byte in chunk:
                digest = ((digest ^ byte) * 0x00000100000001B3) & 0xFFFFFFFFFFFFFFFF
    return digest


def main() -> int:
    parser = argparse.ArgumentParser(
        description=(
            "Stream an MPEG-2 video elementary stream (.m2v), decode it "
            "incrementally on ESP32-P4, and discard decoded frames."
        )
    )
    parser.add_argument("port", help="USB-OTG CDC device, such as /dev/cu.usbmodem…")
    parser.add_argument("input", nargs="?", type=Path, help="MPEG-2 video elementary stream")
    parser.add_argument("--chunk-size", type=int, default=64 * 1024)
    parser.add_argument("--connect-timeout", type=float, default=10.0)
    parser.add_argument("--result-timeout", type=float, default=30.0)
    parser.add_argument(
        "--expected-frames",
        type=int,
        help="fail unless the ESP reports this decoded frame count",
    )
    parser.add_argument(
        "--expected-checksum",
        type=lambda value: int(value, 0),
        help="fail unless the ESP reports this output checksum",
    )
    parser.add_argument(
        "--min-fps",
        type=float,
        help="fail if end-to-end receive/decode speed is below this frame rate",
    )
    parser.add_argument(
        "--benchmark-iterations",
        type=int,
        help="buffer at most 1 MiB, run target oracles, and measure decode-only cycles",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="run the target motion, IDCT, and quantization oracles without streaming input",
    )
    args = parser.parse_args()

    if not 1 <= args.chunk_size <= 1024 * 1024:
        parser.error("--chunk-size must be between 1 byte and 1 MiB")
    if args.connect_timeout <= 0 or args.result_timeout <= 0:
        parser.error("timeouts must be positive")
    if args.min_fps is not None and (
        not math.isfinite(args.min_fps) or args.min_fps <= 0
    ):
        parser.error("--min-fps must be a positive finite number")
    if args.expected_frames is not None and args.expected_frames <= 0:
        parser.error("--expected-frames must be positive")
    if args.expected_checksum is not None and not 0 <= args.expected_checksum < 1 << 64:
        parser.error("--expected-checksum must fit an unsigned 64-bit integer")
    if args.self_test:
        if args.input is not None or args.benchmark_iterations is not None:
            parser.error("--self-test does not accept input or --benchmark-iterations")
        byte_count = 0
    else:
        if args.input is None:
            parser.error("input is required unless --self-test is used")
        try:
            byte_count = args.input.stat().st_size
        except OSError as error:
            parser.error(f"cannot read input: {error}")
        if byte_count == 0:
            parser.error("input must not be empty")
    if args.benchmark_iterations is not None:
        if not 1 <= args.benchmark_iterations <= 20:
            parser.error("--benchmark-iterations must be between 1 and 20")
        if byte_count > 1024 * 1024:
            parser.error("buffered USB benchmarks are limited to 1 MiB")

    fd = os.open(args.port, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
    saved_attributes = termios.tcgetattr(fd)
    buffered = bytearray()
    try:
        tty.setraw(fd)
        termios.tcflush(fd, termios.TCIOFLUSH)
        synchronize(fd, args.connect_timeout, buffered)
        if args.self_test:
            write_all(fd, b"DVDP4-SELFTEST/1\n")
            result = wait_for_prefix(
                fd, b"DVDP4-SELFTEST-OK/1", args.result_timeout, buffered
            )
            print(result.decode("ascii"))
            return 0

        assert args.input is not None
        if args.benchmark_iterations is None:
            command = f"DVDP4-STREAM/2 {byte_count}\n".encode("ascii")
            ready_prefix = b"DVDP4-READY/2"
            result_prefix = b"DVDP4-OK/2"
        else:
            digest = fnv1a64(args.input, args.chunk_size)
            command = (
                f"DVDP4-BENCH/1 {byte_count} {args.benchmark_iterations} "
                f"{digest:#018x}\n"
            ).encode("ascii")
            ready_prefix = b"DVDP4-BENCH-READY/1"
            result_prefix = b"DVDP4-BENCH-OK/1"
        write_all(fd, command)
        ready = wait_for_prefix(fd, ready_prefix, 5.0, buffered)
        ready_fields = parse_fields(ready, ready_prefix)
        if require_int(ready_fields, "bytes") != byte_count:
            raise ValueError("ESP acknowledged the wrong payload size")

        elapsed = stream_file(fd, args.input, args.chunk_size)
        print(
            f"host_send bytes={byte_count} elapsed_s={elapsed:.6f} "
            f"mib_s={byte_count / elapsed / (1024 * 1024):.3f}",
            file=sys.stderr,
        )
        result = wait_for_prefix(fd, result_prefix, args.result_timeout, buffered)
        if args.benchmark_iterations is not None:
            validate_benchmark_result(
                result,
                expected_bytes=byte_count,
                expected_iterations=args.benchmark_iterations,
                expected_frames=args.expected_frames,
                expected_checksum=args.expected_checksum,
                minimum_fps=args.min_fps,
            )
            return 0
        validate_result(
            result,
            expected_bytes=byte_count,
            expected_frames=args.expected_frames,
            expected_checksum=args.expected_checksum,
            minimum_fps=args.min_fps,
        )
    finally:
        termios.tcsetattr(fd, termios.TCSANOW, saved_attributes)
        os.close(fd)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
