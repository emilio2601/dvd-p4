# ESP32-P4 decoder optimizations

This note records the retained architecture-specific and portable optimization
contracts used by the ESP32-P4 real-time decoder. It intentionally omits the
sequence of intermediate measurements and discarded firmware artifacts. The
portable scalar implementations remain correctness references; platform code
owns PIE assembly, memory placement, and unsafe FFI. The serial benchmark
harness additionally owns its cycle counter.

The codec behavior is independently derived from **ITU-T Recommendation H.262
(02/2000), second edition**:

- coefficient syntax and VLCs: clauses 6.2.5–6.2.6, 6.3.10–6.3.11,
  6.3.17–6.3.18, 7.2–7.3, and Annex B Tables B.1, B.3–B.4, B.9–B.10,
  and B.12–B.16;
- inverse quantization: clauses 4.1 and 7.4.1–7.4.5, Tables 7-4 and 7-6;
- inverse DCT: clause 7.5 and normative Annex A; and
- motion reconstruction and prediction: clauses 6.1.3, 7.6.3–7.6.4, 7.6.6,
  7.6.6.4, 7.6.7.1, and 7.6.8.

No existing DVD, player, or codec source was inspected. The scalar numerical
derivations are in `docs/MPEG2_DECODER_DESIGN.md` and `docs/MPEG2_IDCT.md`.

The PIE implementation is based on Espressif's public ESP32-P4 instruction
documentation, including the 128-bit Q registers, signed 16-bit MACs, 64-bit
QACC lanes, XACC dot products, rounded/saturating narrowing, byte arithmetic,
loads/stores, and clamps:

- <https://github.com/espressif/esp-dl/blob/master/tools/agents/skills/esp32p4-pie-simd/SKILL.md>
- <https://github.com/espressif/esp-dl/blob/master/tools/agents/skills/esp32p4-pie-simd/references/instructions.md>

Those documents were accessed on 2026-09-03 and rechecked for accumulator and
narrowing semantics on 2026-09-05.

## Policy and safety boundary

`mpeg2` exposes `InverseDctKernel`, `InverseQuantizationKernel`, and
`MotionCompensationKernel` policies. Portable decoder constructors select Q22
IDCT, scalar inverse quantization, and scalar motion compensation. Every ESP32-P4
build selects the Q15 PIE IDCT, PIE quantization, PIE motion policies, fused
coefficient paths, and measured table/code placement. These are the platform
baseline rather than independently selectable performance features.

Every checked geometry, bounds, syntax, reference-selection, and transaction
decision remains portable Rust. Assembly receives validated fixed-size blocks
or prediction plans. PIE code and unsafe FFI are confined to
`platform/esp32p4`; the ordinary codec build denies unsafe code. Assembly saves
and restores caller-visible PIE configuration and shift state.

## IDCT and intra placement

The selected PIE transform implements the explicit two-round Q15 contract in
`docs/MPEG2_IDCT.md`: a horizontal shift of 14 leaves a Q1 signed-16-bit
intermediate, a vertical shift of 18 accounts for the remaining scale, and both
steps round halves away from zero before final `[-256,255]` saturation. Eight
signed 16-bit MAC lanes produce one output row while QACC retains the wide
accumulator. This contract is intentionally distinct from, and may differ by
one output unit from, the single-round Q22 oracle.

The same kernel handles intra and non-intra coefficient matrices. Inputs used
by 128-bit loads carry an explicit 16-byte alignment contract; relying on the
natural two-byte alignment of an `i16` array previously produced layout-
dependent results and is forbidden. Non-intra entry points write directly into
the caller-owned residual slot, avoiding a returned 128-byte spatial block and
its subsequent copy. The final board oracle compares 8,707 Q15
cases, including boundary-heavy placement cases, against the portable Q15
reference before decoding the benchmark stream.

The intra placement entry clamps and packs eight samples to bytes with PIE.
The six-block entry preserves PIE state once for the complete macroblock while
portable code continues to own frame/field geometry. General and platform
kernels also expose DC-only entry points. An intra block that is DC-only before
quantization can still gain coefficient 63 through mismatch control, so the
specialized transform handles both a pure DC fill and the exact DC-plus-
coefficient-63 case. The portable tests exhaust the reconstructed DC range and
both mismatch outcomes.

On ESP32-P4, intra VLC decode reconstructs DC and
inverse-quantizes each AC coefficient directly at its inverse-scan destination.
It applies saturation and mismatch control at end-of-block, preserving checked
reader positions and transactional DC-predictor rollback. This removes the
separate quantized coefficient array and full inverse-quantization pass. A
feature-gated regression compares default and alternate VLCs, both scan modes,
linear and nonlinear scales, escapes, saturation, mismatch control, reader
position, and predictor state with the portable decode-plus-quantize reference.

## Inverse quantization

The PIE quantizer caches scaled matrix weights independently for intra and
non-intra modes. For a non-intra coefficient `q`, it forms the exact signed
odd value `2*q + sign(q)`, multiplies by `weight*scale`, divides by 32 with
truncation toward zero, and clamps to `[-2048,2047]`. An XACC sum applies
coefficient-63 mismatch control. The sparse retained path writes directly into
the caller-owned aligned array and stops after the decoder's recorded nonzero
coefficient prefix; it avoids redundant initialization and intermediate
128-byte copies while retaining the scalar equation and error boundary.

Before each streamed benchmark, 3,968 deterministic non-intra cases cover
both scale mappings, default and generated matrices, every nonzero scale code,
zero, signed, and saturation-boundary inputs. The complete stream is also
decoded with the portable Q15/quantization oracle and must match the PIE path.

## Coefficient decoding

The H.262 DC-size declarations are compile-time validated and kept as immutable
portable tables. Compact eight-bit primary tables handle common luminance and
chrominance codes; long codes, short tails, and empty primary entries use the
checked scalar reader and preserve its exact position and malformed-versus-
truncated errors.

When at least 16 validated bits remain, primary VLC lookup extracts its prefix
from the existing 16-bit reader window rather than issuing another checked
read.

AC lookup uses a validated ten-bit primary table and compact secondary pages.
When at least 16 bits remain, one alignment-safe window supplies both the
primary prefix and secondary suffix. Short tails and unresolved entries retain
the general checked path. Tests compare all 65,536 two-byte values at all eight
bit alignments, including every shorter tail, against the scalar declarations.

The ESP32-P4 non-intra path inverse-quantizes each signed run-level value as it is
placed. For the common linear-scale/default-matrix case, the H.262 equation
reduces exactly to `(2*q + sign(q)) * quantiser_scale_code`; a const-generic
specialization removes the matrix load, multiply, and division. Mismatch
control is applied from the accumulated reconstructed sum at end-of-block.
The fused path writes only the reconstructed value, rather than first storing
and then reloading the quantized level, and does not maintain the sparse mask
used only by the separate quantizer policy. This removes the separate sparse
dequantization pass and its dead metadata work without changing the portable
scalar reference.

When a slice has the maximum 1,536 bits required by any legal 64-coefficient
escape-coded non-intra block, a bounded specialization omits per-VLC tail
checks. After coefficient index 63 it re-enters the checked reader for the
required end-of-block code, and shorter slice tails use the checked
implementation throughout. Invalid/truncated fallback and coefficient-range
error construction are out of line, retaining absolute diagnostic positions
without expanding the valid hot loop.

The retained predicted-picture loop keeps one authoritative reader through
coefficient and motion syntax. The common first non-intra `1s` code consumes
its sign from the validated lookahead. In the ESP packed-table build, the
checked AC-code reader and payload helper are forced into their single caller;
this removes a large `Result` call ABI while retaining the portable fallback
and exact diagnostics. A general bit-reservoir cache was measured and rejected:
state synchronization and larger live state cost more than repeated windows.

The start-code unit assembler scans ordinary nonzero payload in 16-byte groups
and appends each run in one bounded slice copy. Zero bytes still take the
byte-exact state machine, so prefix recognition, chunk-boundary behavior, and
the first over-limit byte remain unchanged. Complete start-code units already
contained wholly in an input chunk are borrowed directly by the decoder; only
cross-chunk units use assembly storage. This is material for live USB decode
because compressed input no longer incurs one `Vec::push` and one state
transition per ordinary byte or an avoidable copy for every complete unit.

## Motion compensation and residuals

`MotionCompensationKernel` receives a checked `PredictionBlock`; plane bounds,
chroma scaling, and macroblock planning remain portable. The PIE implementation
specializes integer, horizontal, vertical, and diagonal phases outside the row
loop for 8- and 16-sample widths. Rounded two-tap interpolation uses

```text
ceil((a + b) / 2) = (a | b) - ((a ^ b) >> 1).
```

The byte shift is corrected to act as unsigned on the tested silicon. Exact
diagonal interpolation accumulates four unsigned byte vectors in widened QACC
lanes and narrows with the H.262 rounding term:

```text
(a + b + c + d + 2) >> 2.
```

For forward diagonal blocks, the bottom pair of source rows becomes the next
iteration's top pair, eliminating two PSRAM vector loads after the first row.
Bidirectional prediction forms both sources and their rounded average in one
assembly call. Signed residual addition uses an unrolled fixed eight-row PIE
loop. The board runs 123 scalar-versus-PIE motion cases covering both widths,
all phase pairs, forward and bidirectional prediction, residuals, and boundary-
heavy patterns before the stream benchmark.

Splitting a 16-by-16 luma operation into four 8-by-8 records was exact but
slower because record construction and narrower calls outweighed one saved
PSRAM pass. The retained kernel keeps the 16-by-16 shape.

## Code and memory placement

The platform places the small, repeatedly entered PIE assembly section in
internal instruction RAM. Codec table and function placement is selected
automatically when compiling for ESP-IDF; normal codec builds remain
architecture-neutral. The retained set is deliberately selective:
predicted-slice bodies and hot reconstruction, bit-reader, and VLC helpers are
placed only where whole-stream measurements justified the internal-memory cost.
Broad placement and code-size-only decisions were rejected because instruction-
cache layout, not total image size, controlled the observed result.

The ESP-only target advertises the silicon's working unaligned scalar access to
LLVM, but vector coefficient inputs still retain their explicit 16-byte
alignment. Current memory-controller settings and final throughput evidence are
recorded in `docs/ESP32P4_PERFORMANCE.md`.

The USB reader uses 10,000-byte chunks, matching the bounded TinyUSB CDC RX
FIFO. This reduces host-read calls and increases the share of start-code units
that can stay on the borrowed complete-unit path without accumulating the
elementary stream.
