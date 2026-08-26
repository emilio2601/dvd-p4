# MPEG-2 milestone subset

This file is the contract for the first pixel-producing decoder. A valid feature
outside the accepted column must return a typed `UnsupportedFeature`; it must not
produce approximate pixels.

## Accepted initially

| Area | Accepted value |
| --- | --- |
| Stream | MPEG-2 video elementary stream |
| Profile/level | Main Profile/Main Level |
| Chroma | 4:2:0 |
| Sequence | progressive sequence, at most 720x576 |
| Picture | I picture, frame picture, progressive frame |
| DCT mode | frame prediction/frame DCT |
| Quant matrices | MPEG-2 defaults or common intra downloads; valid common non-intra downloads are accepted but unused for I pictures |
| Quantizer scale | linear or non-linear mapping |
| Intra VLC | default or alternate table |
| Scan | zigzag or alternate vertical scan |
| Intra DC precision | syntax values 0 through 3 (8- through 11-bit precision) |
| Motion/concealment | syntax-only concealment frame vectors in intact I pictures; no damaged-stream recovery |
| Timing | progressive `repeat_first_field`/`top_field_first` cadence |
| Output | owned immutable planar 8-bit YUV420 frame handles |

GOP headers and harmless user data may be present. Known metadata extensions are
consumed and preserved or reported even when they do not affect pixels.

## Rejected initially

- MPEG-1 sequences and scalable extensions.
- P/B pictures and all pixel-producing motion compensation.
- Field pictures, field DCT, 16x8, dual-prime, and interlaced prediction.
- Separate chroma quantizer matrices and damaged-stream concealment policy.
- 4:2:2, 4:4:4, scalable profiles, or dimensions above configured limits.

Intra matrix downloads are validated for a DC weight of eight and non-zero
weights, then converted from their transmitted default-zigzag order to
coefficient raster order. Picture-level updates apply to the current picture
and persist until another download or a sequence-header reset. A custom
non-intra matrix is fully consumed and validated, then accepted only as
compatibility syntax because it cannot affect an I picture. Separate chroma
flags violate the accepted 4:2:0 syntax. This preserves precise diagnostics and
prevents accidental desynchronization.

## Ordered implementation slices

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
