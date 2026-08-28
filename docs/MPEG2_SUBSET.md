# MPEG-2 supported subset

This is the sole authoritative contract for the current accepted decoder subset;
roadmap history and feature-specific notes do not broaden it. A valid feature outside the accepted column
must return `DecodeError::Unsupported` carrying a typed `UnsupportedError`; it
must not produce approximate pixels.

## Current accepted subset

| Area | Accepted value |
| --- | --- |
| Stream | MPEG-2 video elementary stream |
| Profile/level | Main Profile/Main Level |
| Chroma | 4:2:0 |
| Sequence | progressive or interlaced sequence, at most 720x576 |
| Picture | I, P, or B frame picture, or a legal I/I, I/P, P/P, or B/B field pair |
| DCT mode | frame-picture frame or field DCT |
| Quant matrices | MPEG-2 defaults or common intra and non-intra downloads |
| Quantizer scale | linear or non-linear mapping |
| Intra VLC | default or alternate table |
| Scan | zigzag or alternate vertical scan |
| Intra DC precision | syntax values 0 through 3 (8- through 11-bit precision) |
| Motion/concealment | forward, backward, and bidirectional frame- or field-based prediction; field-picture 16x8; frame- and field-picture dual-prime; P/B skips; syntax-only intra concealment vectors; no damaged-stream recovery |
| Timing | one output per progressive frame; legal interlaced field-order and repeat-first-field cadence |
| Output | owned immutable planar 8-bit YUV420 frame handles |

GOP headers and harmless user data may be present. Sequence-display,
picture-display, copyright, and quant-matrix extensions are consumed and
preserved or reported even when they do not affect pixels. Camera-parameters
and ITU-T picture extensions are identified, bounded, and skipped as opaque
metadata.

The decoder retains at most two complete I/P anchors plus one writable
candidate. A P picture requires the latest anchor before allocation. B pictures
use the retained past/future pair, with an optional past anchor for valid
backward-only or intra leading pictures. A completed B is emitted immediately
and never retained. I/P output is delayed and rotated according to H.262
clause 6.1.1.11. A failed candidate is never published or allowed to rotate
anchors.

## Outside the current subset

- MPEG-1 sequences and scalable extensions.
- Future reserved extension identifiers.
- Damaged-stream concealment and resynchronization policy.
- 4:2:2, 4:4:4, scalable profiles, or dimensions above configured limits.

This is an MPEG-2 elementary-stream implementation claim, not a universal Main
Profile decoder-conformance claim. H.262 clause 8.1 also requires legacy MPEG-1
decoding, which remains outside the project. For 4:2:0,
`load_chroma_*_quantiser_matrix` is normatively zero; separate chroma matrix
downloads are therefore not an MP@ML gap.

Intra matrix downloads are validated for a DC weight of eight and non-zero
weights, then converted from their transmitted default-zigzag order to
coefficient raster order. Picture-level updates apply to the current picture
and persist until another download or a sequence-header reset. A custom
non-intra matrix is fully consumed, validated, inverse-scanned, and applied to
coded P residuals. Separate chroma
flags violate the accepted 4:2:0 syntax. This preserves precise diagnostics and
prevents accidental desynchronization.

## Historical implementation slices

The original M2 implementation order through progressive I-picture output was:

1. Bounded start-code units and structured stream offsets.
2. Bit-reader peek/read/skip and a checked VLC primitive.
3. Sequence, GOP, picture, extension, and slice header parsing.
4. Strict subset validator and typed error taxonomy.
5. Checked frame layout plus host allocator.
6. Slice state, predictor reset, address increment, and I macroblock modes.
7. Luma/chroma DC decoding, precision-selected resets, and independent predictors.
8. Default/alternate intra AC decoding, EOB, MPEG-2 escape, and inverse scan.
9. Inverse quantization, saturation, and mismatch control.
10. Deterministic scalar IDCT and block placement.
11. Streaming decoder integration and complete progressive I-picture emission.
12. Visible-plane hashing, Y then Cb then Cr, excluding coded padding.
13. Truncation/property/fuzz hardening, then the P4 adapter.

Notable correctness traps include slice DC-predictor resets, the initial
macroblock address within a slice row, MPEG-2 rather than MPEG-1 escape semantics,
signed inverse-quantization truncation, coefficient-63 mismatch adjustment,
macroblock-rounded storage, and excluding padding from hashes.

Interlaced frame-picture syntax, addressing, transaction, and output policy is
specified in `docs/MPEG2_INTERLACED_FRAME_PICTURES.md`.
