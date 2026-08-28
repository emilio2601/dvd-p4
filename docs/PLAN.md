# Implementation plan

## Milestone M0 — repository and contracts

Status: complete for the documented host and ESP-IDF compile-smoke scope.

- Host Cargo workspace and CI-quality test commands.
- Portable input contracts.
- Streaming start-code scanner and bit reader.
- Host `inspect-m2v` command.
- ESP32-P4 Rust/ESP-IDF compile smoke test.

Exit: host tests pass, an elementary stream can be traced, and the embedded
package links the portable crates without changing their source.

## Milestone M1 — typed MPEG-2 headers

Status: complete for the current supported subset.

- Sequence header and sequence extension.
- GOP and picture headers.
- Picture-coding extension.
- Slice boundaries and a structured trace.
- Explicit validation of the initial supported subset.

Exit: known and generated streams produce checked-in syntax traces; unsupported
features fail with a typed reason.

## Milestone M2 — progressive intra pictures

Status: complete. The milestone name records the original implementation slice;
the portable decoder has since advanced through progressive and interlaced
frame I/P/B pictures.

- Slice state and DC predictor resets.
- Macroblock address increment and intra macroblock modes.
- Luma/chroma DC and intra AC VLC decoding.
- Escape, end-of-block, zigzag scan, inverse quantization, mismatch control.
- Correctness-first scalar 8x8 IDCT and YUV420 reconstruction.
- Visible-row frame hashing, host raw output, and tolerant pixel metrics.

Initial M2 constraints were MPEG-2 Main Profile/Main Level, 4:2:0, progressive
sequence, frame I-pictures, and frame DCT. The portable decoder now also accepts
validated common intra and non-intra matrices from sequence headers and
picture-level quant-matrix extensions, both quantizer-scale mappings, both intra
coefficient VLCs and scans, and all four intra DC precisions. Progressive P
frame pictures apply the active non-intra matrix to coded residuals and use the
last complete I/P anchors for forward, backward, or bidirectional prediction.
Interlaced-sequence frame pictures additionally support macroblock-adaptive
frame/field prediction, frame/field DCT, and field-order cadence metadata.
Separate chroma matrices remain deferred.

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

## Video slices after M2

1. Complete: remaining progressive intra variants and cadence validation;
   Main Level progressive sequences reject repeat-first-field as required by
   H.262 Table 8-7.
2. Complete for the current progressive frame scope: P pictures, skipped
   macroblocks, half-pixel forward prediction, residuals, and reference ownership.
3. Complete: progressive B pictures, two-anchor ownership, and presentation
   reordering.
4. Complete through field-picture M4: interlaced geometry and cadence,
   frame/field prediction and DCT for frame pictures, complete-frame I/I field
   assembly, simple I/P, P/P, and B/B field prediction with second-field
   self-reference, 16x8 prediction, field-picture dual-prime, and intact-stream
   field concealment-vector syntax. Frame-picture dual-prime and typed
   picture-display/copyright metadata are also complete. Damaged-stream
   recovery remains an explicit unsupported boundary. See
   `docs/MPEG2_FIELD_PICTURES.md`.
5. Later: future reserved-extension tolerance, damaged-stream recovery,
   MPEG-1 compatibility, and broader PAL/NTSC coverage.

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
