# Implementation plan

## Milestone M0 — repository and contracts

- Host Cargo workspace and CI-quality test commands.
- Portable input contracts.
- Streaming start-code scanner and bit reader.
- Host `inspect-m2v` command.
- ESP32-P4 Rust/ESP-IDF compile smoke test.

Exit: host tests pass, an elementary stream can be traced, and the embedded
package links the portable crates without changing their source.

## Milestone M1 — typed MPEG-2 headers

- Sequence header and sequence extension.
- GOP and picture headers.
- Picture-coding extension.
- Slice boundaries and a structured trace.
- Explicit validation of the initial supported subset.

Exit: known and generated streams produce checked-in syntax traces; unsupported
features fail with a typed reason.

## Milestone M2 — progressive intra pictures

- Slice state and DC predictor resets.
- Macroblock address increment and intra macroblock modes.
- Luma/chroma DC and intra AC VLC decoding.
- Escape, end-of-block, zigzag scan, inverse quantization, mismatch control.
- Correctness-first scalar 8x8 IDCT and YUV420 reconstruction.
- Visible-row frame hashing, host raw output, and tolerant pixel metrics.

Initial constraints were MPEG-2 Main Profile/Main Level, 4:2:0, progressive
sequence, frame I-pictures, and frame DCT. Host follow-on work now accepts a
validated custom intra matrix from the sequence header or a picture-level
quant-matrix extension, both quantizer-scale mappings, both intra coefficient
VLCs and scans, and all four intra DC precisions. Valid common non-intra matrices
are accepted but unused until inter-picture prediction; separate chroma matrices
remain deferred.

Exit: tiny generated streams and applicable conformance material match their
reference results under the declared exact/tolerant comparison mode.

## Milestone M3 — ESP32-P4 parity

Status: deferred until an ESP32-P4 board is available. Host-side elementary
decoder work may continue through the subsequent video slices without claiming
the M3 exit gate. Resume M3 before platform integration so PSRAM allocation,
microSD input, diagnostics, parity, and hardware throughput are validated on the
actual board and silicon revision.

- Rust + ESP-IDF application and microSD byte source.
- PSRAM-backed frame allocator.
- Serial commands: `decode-test`, `benchmark`, and `mem`.
- Identical ordered hashes on host and hardware.
- Separate timing with hashing enabled and disabled.

Exit: the same `.m2v` produces the same manifest on both platforms, with stable
memory use and reported throughput. Real-time speed is measured, not yet required.

## Subsequent video slices

1. Complete remaining intra variants; repeat-first-field timing is implemented.
2. P pictures, skipped macroblocks, half-pixel motion compensation, references.
3. B pictures and decode/display reordering.
4. Field pictures and interlaced prediction/DCT modes.
5. Sequence changes, damaged streams, MPEG-1 compatibility, PAL/NTSC coverage.

Program Stream, audio, DVD filesystem/navigation, and display work begins only
after the elementary decoder has trustworthy regression and conformance results.

## Parallel work policy

Parallel agents may own independent review or implementation slices such as:

- specification-indexed syntax notes and test cases;
- host test harness/manifests;
- ESP-IDF packaging and hardware diagnostic shell;
- a codec module whose public interface is already agreed.

One integration owner controls shared types, workspace manifests, frame ownership,
and decoder state. No two agents edit the same codec module concurrently.
