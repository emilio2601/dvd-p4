# MPEG-2 video reference index

This index records the authorized specification material used to design the
`mpeg2` crate. It is a clause map, not a copy of the specification. Do not add
standards documents or electronic inserts to the repository.

## Normative reference

**ITU-T Recommendation H.262 (02/2000), second edition**, *Information
technology — Generic coding of moving pictures and associated audio
information: Video*. The ITU records this edition as identical to ISO/IEC
13818-2:2000 and makes the English publication freely available from its
official recommendation page.

- Publisher record: <https://www.itu.int/rec/T-REC-H.262-200002-S/en>
- Persistent catalogue record: <https://handle.itu.int/11.1002/1000/5143>
- Approval date: 2000-02-17
- Reviewed English PDF SHA-256:
  `3d38fcd0096da6d27b4c63f3483cc65e55bbd61e254c9213fccf8f0d2df23617`
- Repository status: referenced externally; never checked in

The 2000 edition is used because it consolidates the 1995 text, Corrigenda 1
and 2, and Amendments 1 through 6. Later additions are outside the initial
Main Profile/Main Level subset unless a design note explicitly adds them.

## Implementation clause map

| Repository area | H.262 (02/2000) clauses and tables | Use |
| --- | --- | --- |
| Start-code scanning and units | 6.2.1, Table 6-1; 6.3.2 | Prefix recognition, code classification, and unit boundaries |
| Video-sequence termination | 6.2.2 | Normative `sequence_end_code` handling plus the documented interoperability policy that treats clean EOF after a complete coded picture as an implicit output boundary |
| Sequence header | 6.2.2.1; 6.3.3 | Field order, marker bit, dimensions, rates, buffer parameters, and matrix presence flags |
| Sequence-header quantizer matrices | 6.2.2.1; 6.3.3; 6.3.11; 7.3.1; 7.4.1–7.4.5; Figure 7-2; Tables 7-4–7-6 | Presence flags, complete 64-byte reads, DC/non-zero constraints, default-zigzag download order, reset-to-default behavior, and retained common intra/non-intra weights used by I/P/B reconstruction; see `docs/MPEG2_DECODER_DESIGN.md` |
| Picture-level quantizer-matrix updates | 6.2.3.2; 6.3.11; 7.3.1; 7.4.1–7.4.5; Figure 7-2; Tables 7-4–7-6; Annex E Table E.9 | Extension ordering, complete optional matrix reads, common 4:2:0 intra/non-intra replacement and persistence, current-picture application, and chroma-flag constraints; see `docs/MPEG2_DECODER_DESIGN.md` |
| Sequence extension | 6.2.2.3; 6.3.5; Table 6-2 | Extension identifier, profile/level byte, size and rate extensions, chroma format, and progressive flag |
| Sequence display extension | 6.2.2.4; 6.3.6; Tables 6-6 through 6-9 | Optional source video format, colour description, and intended display rectangle |
| Group and picture headers | 6.2.2.6, 6.2.3; 6.3.8 through 6.3.10; Tables 6-11 through 6-14 | Time code, picture type, VBV delay, and picture-coding controls |
| Picture metadata extensions | 6.2.2.2.1, 6.2.3.3, 6.2.3.6–6.2.3.7.2; 6.3.1, 6.3.12, 6.3.15, 6.3.19–6.3.20; Table 6-2 | Conditional signed frame-centre offsets and copyright identification are validated and retained as typed trace events; camera-parameters and ITU-T extensions are identified and skipped as bounded opaque metadata without affecting pixels |
| Slice header | 6.2.4; 6.3.16 | Vertical position, quantizer scale, optional slice identity, and first-macroblock bit position |
| Initial intra macroblock syntax | 6.1.2, 6.2.5, 6.3.17, 7.2.1; Annex B Tables B.1–B.2 | Slice address reset, address increment and escape, I-picture macroblock mode, quantizer update, and DC predictor reset |
| Progressive frame motion vectors | 4.1; 6.2.5, 6.2.5.2.1; 6.3.10; 7.6.3.1, 7.6.3.3–7.6.3.4, 7.6.3.9; Annex B Table B.10 | Motion-code and residual syntax, predictor reconstruction and wraparound, frame PMV updates and resets, and syntax-only intra concealment vectors; see `docs/MPEG2_DECODER_DESIGN.md` |
| Progressive P frame pictures | 4.1; 6.1.2; 6.2.5–6.2.6; 6.3.10–6.3.11, 6.3.17–6.3.18; 7.2–7.6.8; clause 8; Annex B Tables B.1, B.3, B.9, B.10, and B.14 | P macroblock modes, coded and skipped addresses, non-intra residuals, forward half-sample prediction, reference ownership, and complete-frame emission; see `docs/MPEG2_DECODER_DESIGN.md` |
| Progressive B frame pictures and reordering | 4.1; 6.1.1.11; 6.1.2; 6.2.3–6.2.6; 6.3.8–6.3.11, 6.3.17–6.3.18; 7.2–7.6.8, 7.12; Figure 7-11; Annex B Tables B.1, B.4, B.9, B.10, and B.14; Annex E Table E.8 | B modes, independent direction PMVs, skip inheritance, two-source prediction/rounding, two-anchor ownership, GOP policy, and presentation-order output; see `docs/MPEG2_DECODER_DESIGN.md` |
| Interlaced frame pictures | 4.1; 6.1.1.1–6.1.1.4; 6.1.3; 6.2.3.1; 6.2.5–6.2.5.2.1; 6.3.3, 6.3.10, 6.3.17; 7.1, 7.2.1, 7.6–7.6.8, 7.12; 8.2.1; Figures 6-10, 6-13, 6-14; Tables 6-13, 6-17, 6-19, 7-7–7-12, 7-14, 8-5, 8-7; Annex B Tables B.3, B.4, B.9–B.11, B.14 | Interlaced geometry and presentation-order cadence validation, repetition constraints, conditional motion/DCT syntax, field-format PMVs and field selection, frame dual-prime derivation, strided scalar prediction, field DCT, skips, and frame-level reference ownership; see `docs/MPEG2_DECODER_DESIGN.md` |
| Field pictures and complete-frame assembly | 3.20–3.24, 3.54, 3.57, 3.64, 3.67, 3.74, 3.90, 3.95, 3.108–3.111, 3.118; 6.1.1.1, 6.1.1.3–6.1.1.8, 6.1.1.11, 6.1.2–6.1.3; 6.2.2–6.2.5.2; 6.3.3, 6.3.9–6.3.10, 6.3.16–6.3.17.3; 7.1, 7.6.1–7.6.7.4, 7.12; clause 8 and Table 8-5; Tables 6-14, 6-18, 7-10–7-14; Annex B Tables B.2–B.4, B.10–B.11 | Legal field pairs, per-field metadata, one-lease assembly, second-P self-reference, complete-frame anchors/reordering, field geometry, simple, 16x8, and dual-prime prediction, no-intervening-B enforcement, syntax-only concealment vectors, and output cadence are implemented; damaged-stream recovery remains separate policy work; see `docs/MPEG2_FIELD_PICTURES.md` |
| Intra DC block syntax | 6.2.6, 6.3.18, 7.2.1; Tables 7-1–7-2; Annex B Tables B.12–B.13 | Luma/chroma DC-size VLCs, signed differentials, component predictor selection/update, and precision-selected reset values and bounds |
| Intra AC block syntax and scan | 6.2.6, 6.3.10, 6.3.18, 7.2.2–7.3; Table 7-3; Figures 7-2–7-3; Annex B Tables B.14–B.16 | Default/alternate run-level VLCs, sign bits, end-of-block, MPEG-2 escape fields, coefficient bounds, and normal/alternate inverse scan |
| Intra inverse quantization | 4.1; 6.3.10–6.3.11; 7.4.1–7.4.5; Tables 6-13 and 7-4–7-6; Figure 7-4 | Default or downloaded intra weights, precision-selected DC multiplier, linear and non-linear quantizer scale mappings, signed truncation toward zero, coefficient saturation, and coefficient-63 mismatch control; see `docs/MPEG2_DECODER_DESIGN.md` |
| Non-intra inverse quantization | 4.1; 6.3.11; 7.4.1–7.4.5; Tables 7-4 and 7-6 | Signed odd reconstruction, active non-intra matrix and quantizer scale, truncation toward zero, saturation, and coefficient-63 mismatch control; see `docs/MPEG2_DECODER_DESIGN.md` |
| Scalar 8-by-8 inverse DCT | 7.5; normative Annex A; IEEE Std 1180-1990 as incorporated by Annex A | Normalized transform, signed nearest-integer rounding, output saturation, accumulator bounds, and accuracy requirements; see `docs/MPEG2_IDCT.md` |
| Progressive 4:2:0 intra reconstruction | 6.1.3; 6.3.17; Figure 6-10; 7.6 and 7.6.8 | Six-block Y/Cb/Cr order, absolute macroblock addressing, zero intra prediction, sample saturation, and caller-owned planar placement; see `docs/MPEG2_DECODER_DESIGN.md` |
| Progressive intra-slice integration | 5.2.2–5.2.3; 6.2.4–6.2.6; 6.3.16–6.3.18; 7.1–7.6; Annex B Tables B.1–B.2, B.12–B.14, and B.16 | Slice termination lookahead, zero alignment, address and quantizer continuation, DC predictor state, six-block decoding, and reconstruction pipeline; see `docs/MPEG2_DECODER_DESIGN.md` |
| Streaming picture reconstruction | 6.1.1.4; 6.1.2–6.1.2.2; 6.2.3.7; 6.2.4–6.2.6; 6.3.16–6.3.18; 7.1; Table 8-5 | Shared header state, caller-allocated frame lifetime, raster-ordered non-overlapping slice coverage, restricted-structure completeness, picture boundary, emission, and failure behavior; see `docs/MPEG2_DECODER_DESIGN.md` |
| Visible 4:2:0 frame traversal | 6.1.1.2; 6.1.1.8; 6.1.3 | Component geometry for the project-defined Y/Cb/Cr visible-row traversal; SHA-256 itself follows NIST FIPS 180-4; see `docs/TESTING.md` |
| Profile and level validation | Clause 8, Tables 8-1 through 8-3, 8-5, and 8-8; Annex E, Table E-23 | Main Profile/Main Level identification, syntax availability, and parameter ceilings |
| Current decoder subset | Annex A plus `docs/MPEG2_SUBSET.md` | Normative parameter context plus stricter project limits |

Bit offsets and fixture values in tests are independently transcribed from the
syntax descriptions named above. Fixtures are assembled by test-only helpers
that do not call production parsers or reuse production tables.

## Non-normative project references

- `docs/MPEG2_SUBSET.md` defines the deliberately smaller pixel-decoding
  subset and rejection policy.
- `docs/MPEG2_DECODER_DESIGN.md` records the current implementation invariants.
- `docs/ARCHITECTURE.md` defines streaming, allocation, and `no_std` boundaries.
- `docs/TESTING.md` defines independent fixture and oracle records.
- `docs/PROVENANCE.md` controls all permitted implementation inputs.

Existing codec or player source is not an implementation reference. When an
executable is later used as a black-box generator or oracle, its version,
command, binary or input digest, output layout, and outcome belong in the test
manifest described by `docs/TESTING.md`.
