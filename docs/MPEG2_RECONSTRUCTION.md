# MPEG-2 progressive intra reconstruction

## Normative basis

The implementation is derived from **ITU-T Recommendation H.262 (02/2000),
second edition**. Clause 6.1.3 and Figure 6-10 define a 4:2:0 macroblock as four
luma blocks in 2-by-2 raster order followed by one Cb block and one Cr block.
Clause 6.3.17 defines `macroblock_address` as an absolute position, with zero at
the top-left, and gives `mb_column = macroblock_address % mb_width`. The row is
therefore the corresponding integer quotient for the specification's raster
ordering.

Clauses 7.6 and 7.6.8 define decoded samples. For an intra macroblock no
prediction is formed, so `p[y][x]` is zero. Each IDCT output `f[y][x]` is added
to that zero prediction and saturated to the decoded sample interval `[0, 255]`.
There is no additional 128 level shift at this stage; the reconstructed intra
DC coefficient already represents the coded sample level.

The ITU publication remains external and is not stored in this repository:
<https://www.itu.int/rec/T-REC-H.262-200002-S/en>.

## Storage mapping

For macroblock row `r` and column `c`, luma blocks 0, 1, 2, and 3 begin at
`(16c, 16r)`, `(16c + 8, 16r)`, `(16c, 16r + 8)`, and
`(16c + 8, 16r + 8)`. Cb block 4 and Cr block 5 each begin at `(8c, 8r)` in
their respective half-resolution planes. Rows use the strides and plane
offsets recorded in `FrameLayout`.

Placement covers the macroblock-rounded coded dimensions. Samples outside the
visible dimensions remain coded padding and can be excluded by a later output
or hashing layer.

## Failure boundary

The reference path writes into caller-owned contiguous Y, Cb, and Cr storage.
It validates the absolute address and the complete frame length before the
first write, so every reported error leaves the destination unchanged. The
operation performs no allocation, I/O, logging, or platform-specific work.
