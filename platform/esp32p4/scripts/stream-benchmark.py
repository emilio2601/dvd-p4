#!/usr/bin/env python3
"""Send one bounded MPEG-2 sample through the ESP32-P4 serial benchmark."""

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


def fnv1a64(data: bytes) -> int:
    digest = 0xCBF29CE484222325
    for byte in data:
        digest ^= byte
        digest = (digest * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return digest


def write_all(fd: int, data: bytes) -> None:
    while data:
        try:
            written = os.write(fd, data)
        except BlockingIOError:
            select.select([], [fd], [], 1.0)
            continue
        data = data[written:]


def read_available(fd: int, timeout: float, buffered: bytearray) -> None:
    readable, _, _ = select.select([fd], [], [], timeout)
    if not readable:
        return
    try:
        chunk = os.read(fd, 4096)
    except BlockingIOError:
        return
    if not chunk:
        return
    sys.stdout.buffer.write(chunk)
    sys.stdout.buffer.flush()
    buffered.extend(chunk)
    if len(buffered) > 64 * 1024:
        del buffered[: len(buffered) - 64 * 1024]


def read_until(fd: int, token: bytes, timeout: float, buffered: bytearray) -> None:
    deadline = time.monotonic() + timeout
    while token not in buffered:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError(f"timed out waiting for {token!r}")
        read_available(fd, remaining, buffered)


def read_line_containing(
    fd: int, token: bytes, timeout: float, buffered: bytearray
) -> bytes:
    deadline = time.monotonic() + timeout
    while True:
        token_start = buffered.find(token)
        if token_start >= 0:
            line_end = buffered.find(b"\n", token_start)
            if line_end >= 0:
                line_start = buffered.rfind(b"\n", 0, token_start) + 1
                line = bytes(buffered[line_start:line_end]).rstrip(b"\r")
                # Discard all pre-summary output so an earlier command-loop
                # readiness marker cannot satisfy the post-summary wait.
                del buffered[: line_end + 1]
                return line

        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError(f"timed out waiting for a complete {token!r} line")
        read_available(fd, remaining, buffered)


def expected_checksum(value: str) -> int:
    text = value.lower().removeprefix("0x")
    try:
        checksum = int(text, 16)
    except ValueError as error:
        raise argparse.ArgumentTypeError("checksum must be hexadecimal") from error
    if not 0 <= checksum <= 0xFFFFFFFFFFFFFFFF:
        raise argparse.ArgumentTypeError("checksum must fit in 64 bits")
    return checksum


def parse_summary(line: bytes) -> dict[str, str]:
    try:
        text = line.decode("ascii")
    except UnicodeDecodeError as error:
        raise ValueError("serial_stream_summary is not ASCII") from error
    marker = "serial_stream_summary"
    marker_start = text.find(marker)
    if marker_start < 0:
        raise ValueError("serial_stream_summary marker is missing")

    fields: dict[str, str] = {}
    for token in text[marker_start + len(marker) :].split():
        if "=" not in token:
            continue
        key, value = token.split("=", 1)
        if key in fields:
            raise ValueError(f"serial_stream_summary repeats {key}")
        fields[key] = value
    return fields


def require_summary_int(fields: dict[str, str], name: str, base: int = 10) -> int:
    try:
        return int(fields[name], base)
    except KeyError as error:
        raise ValueError(f"serial_stream_summary lacks {name}") from error
    except ValueError as error:
        raise ValueError(f"serial_stream_summary has invalid {name}") from error


def validate_summary(
    line: bytes,
    *,
    input_bytes: int,
    iterations: int,
    expected_frames_per_iteration: int,
    expected_output_checksum: int,
    minimum_fps: float,
) -> None:
    fields = parse_summary(line)
    reported_input_bytes = require_summary_int(fields, "input_bytes")
    reported_iterations = require_summary_int(fields, "iterations")
    decoded_frames = require_summary_int(fields, "decoded_frames")
    output_checksum = require_summary_int(fields, "checksum", 16)
    if reported_input_bytes != input_bytes:
        raise ValueError(
            "serial input byte count mismatch: "
            f"expected {input_bytes}, received {reported_input_bytes}"
        )
    if reported_iterations != iterations:
        raise ValueError(
            "serial iteration count mismatch: "
            f"expected {iterations}, received {reported_iterations}"
        )

    expected_frames = expected_frames_per_iteration * iterations
    if decoded_frames != expected_frames:
        raise ValueError(
            "decoded frame count mismatch: "
            f"expected {expected_frames}, received {decoded_frames}"
        )
    if output_checksum != expected_output_checksum:
        raise ValueError(
            "decoded output checksum mismatch: "
            f"expected {expected_output_checksum:#018x}, received {output_checksum:#018x}"
        )

    fps_field = (
        "realtime_fps" if "realtime_fps" in fields else "pie_non_intra_idct_fps"
    )
    try:
        realtime_fps = float(fields[fps_field])
    except KeyError as error:
        raise ValueError(
            "serial_stream_summary lacks realtime_fps or pie_non_intra_idct_fps"
        ) from error
    except ValueError as error:
        raise ValueError(f"serial_stream_summary has invalid {fps_field}") from error
    if not math.isfinite(realtime_fps):
        raise ValueError(f"serial_stream_summary has non-finite {fps_field}")
    if realtime_fps < minimum_fps:
        raise ValueError(
            "real-time threshold missed: "
            f"{fps_field}={realtime_fps:.3f}, minimum={minimum_fps:.3f}"
        )

    print(
        "benchmark validated "
        f"frames={decoded_frames} checksum={output_checksum:#018x} "
        f"{fps_field}={realtime_fps:.3f} minimum_fps={minimum_fps:.3f}",
        file=sys.stderr,
    )


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("port")
    parser.add_argument("input", type=Path)
    parser.add_argument("iterations", type=int)
    parser.add_argument("--baud", type=int, default=2_000_000)
    parser.add_argument(
        "--expected-frames-per-iteration",
        type=int,
        required=True,
        metavar="FRAMES",
        help="expected decoded frames from one input-stream decode",
    )
    parser.add_argument(
        "--expected-checksum",
        type=expected_checksum,
        required=True,
        metavar="HEX",
        help="expected per-decode output checksum in hexadecimal",
    )
    parser.add_argument(
        "--min-fps",
        type=float,
        default=24.0,
        help="minimum uninstrumented decode throughput (default: 24.0)",
    )
    args = parser.parse_args()

    data = args.input.read_bytes()
    if not 1 <= len(data) <= 1024 * 1024:
        parser.error("input size must be between 1 byte and 1 MiB")
    if not 1 <= args.iterations <= 20:
        parser.error("iterations must be between 1 and 20")
    if args.expected_frames_per_iteration < 1:
        parser.error("expected frames per iteration must be positive")
    if not math.isfinite(args.min_fps) or args.min_fps <= 0:
        parser.error("minimum FPS must be a positive finite number")
    digest = fnv1a64(data)
    fd = os.open(args.port, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
    saved_attributes = termios.tcgetattr(fd)
    buffered = bytearray()
    try:
        tty.setraw(fd)
        baud_constant = getattr(termios, f"B{args.baud}", None)
        if baud_constant is None:
            parser.error(f"host termios does not support {args.baud} baud")
        attributes = termios.tcgetattr(fd)
        attributes[4] = baud_constant
        attributes[5] = baud_constant
        termios.tcsetattr(fd, termios.TCSANOW, attributes)
        termios.tcflush(fd, termios.TCIOFLUSH)
        command = (
            f"stream-benchmark {len(data)} {args.iterations} {digest:016x}\n"
        ).encode("ascii")
        write_all(fd, command)
        read_until(fd, b"stream ready bytes=", 5.0, buffered)

        started = time.monotonic()
        write_all(fd, data)
        read_until(fd, b"stream received bytes=", 10.0, buffered)
        elapsed = time.monotonic() - started
        print(
            f"host transfer elapsed={elapsed:.6f}s throughput={len(data) / elapsed / (1024 * 1024):.3f} MiB/s",
            file=sys.stderr,
        )
        summary = read_line_containing(fd, b"serial_stream_summary", 60.0, buffered)
        validate_summary(
            summary,
            input_bytes=len(data),
            iterations=args.iterations,
            expected_frames_per_iteration=args.expected_frames_per_iteration,
            expected_output_checksum=args.expected_checksum,
            minimum_fps=args.min_fps,
        )
        read_until(fd, b"serial command reader ready", 5.0, buffered)
    finally:
        termios.tcsetattr(fd, termios.TCSANOW, saved_attributes)
        os.close(fd)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
