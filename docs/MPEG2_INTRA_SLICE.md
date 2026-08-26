# MPEG-2 progressive intra-slice integration

## Normative basis

The implementation is derived from **ITU-T Recommendation H.262 (02/2000),
second edition**, clauses 5.2.2 through 5.2.3, 6.2.4 through 6.2.6, 6.3.16
through 6.3.18, and 7.1 through 7.6. The relevant variable-length codes are
defined by Annex B Tables B.1, B.2, and B.12 through B.16. The ITU
publication remains external:
<https://www.itu.int/rec/T-REC-H.262-200002-S/en>.

The slice grammar decodes at least one macroblock and continues until the next
23 bits are zero. The following `next_start_code()` syntax requires zero bits
to byte alignment and permits additional zero bytes. Since `StartCodeUnit`
already removes the next 24-bit start-code prefix, the decoder performs the
23-bit test using available payload bits followed conceptually by the prefix's
leading zeros, then verifies that every retained padding bit is zero.

Clause 6.3.17 resets `previous_macroblock_address` from the slice row and defines
absolute address continuation. The first address increment may place a slice
anywhere within its row. Later increments greater than one would identify
skipped macroblocks; clause 6.3.17 forbids those in the accepted non-scalable
I-picture subset. A macroblock quantizer update becomes the effective scale for
following macroblocks. Clause 7.2.1 resets the three intra DC predictors to
`2^(7 + intra_dc_precision)` at each slice boundary and carries each component
predictor between its blocks.

## Integration and failure boundary

For each macroblock, the reference path decodes four luma, one Cb, and one Cr
block, then applies inverse quantization with the current validated intra
matrix, picture-selected coefficient VLC, inverse scan, DC precision, and
quantizer scale mapping, followed by mismatch control, the scalar IDCT, and
planar reconstruction. All six
transformed blocks are held in fixed-size stack storage; no allocation occurs
in the codec path. The matrix-aware entry point is an explicit scalar-kernel
boundary; the earlier default-control entry points remain compatibility wrappers
over the same reference loop.

The caller's complete frame length is checked before parsing. A macroblock is
placed only after all six blocks succeed. Therefore an error cannot partially
write its current macroblock, while macroblocks completed earlier in the slice
remain available for deterministic streaming error handling.
