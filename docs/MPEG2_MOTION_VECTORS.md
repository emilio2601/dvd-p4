# MPEG-2 frame-picture motion vectors

## Normative basis

The implementation is derived from **ITU-T Recommendation H.262 (02/2000),
second edition**, clauses 4.1, 6.2.5, 6.2.5.2.1, 6.3.10, 7.6.3.1,
7.6.3.3, 7.6.3.4, 7.6.3.6, and 7.6.3.9, Tables 7-7 through 7-12 and
7-14, plus Annex B Tables B.10 and B.11. The ITU
publication remains external:
<https://www.itu.int/rec/T-REC-H.262-200002-S/en>.

Table B.10 supplies the allocation-free `motion_code` VLC. A non-zero code
carries a sign bit. `motion_residual` follows each non-zero component only when
`f_code - 1` is non-zero. Horizontal syntax precedes vertical syntax.

For one component, let `r_size = f_code - 1`, `f = 1 << r_size`, and use the
primary frame predictor for that axis. A zero code has zero differential.
Otherwise the differential magnitude is
`((abs(motion_code) - 1) * f) + motion_residual + 1`, with the decoded sign.
The differential is added to the predictor and wrapped once into
`[-16 * f, 16 * f - 1]`. A progressive frame vector updates both frame PMV
slots of its selected direction. For field-format vectors in a frame picture,
the vertical predictor is `PMV DIV 2` using floor division; the reconstructed
field-unit vertical value is stored into PMV multiplied by two. The two
field-format vectors update their slots independently. P pictures use the forward bank; B pictures
update forward and backward independently and preserve the inactive bank across
direction changes.

Frame-picture dual-prime in P pictures uses one field-format encoded vector and
two interleaved `dmvector` values. Its same-parity vector and two
`top_field_first`-dependent opposite-parity vectors update both forward PMV
slots only after complete syntax. The scalar reconstruction validates and
averages both parity sources independently for the top and bottom destination
fields. B-picture motion type `11` is forbidden at its controlling bits.

## Initial consumers and accepted syntax

The first consumer is syntax-only concealment motion vectors in intact frame
and field pictures. When `concealment_motion_vectors` is set, every intra
macroblock carries one forward vector followed by a marker bit. Frame pictures
implicitly use frame-based motion. Field pictures implicitly use field-based
motion and carry `motion_vertical_field_select`; no `motion_type` is
transmitted. The decoder parses and reconstructs the vector so predictor state
has normative continuity, verifies the marker, and then discards the vector.
It does not read a reference frame, change reconstructed intra samples, or
attempt damaged-stream recovery.

Without concealment vectors, an I picture still requires all `f_code` values to
be 15. With concealment vectors, the forward values must satisfy the Main Level
axis limits: horizontal 1 through 8 and vertical 1 through 5. Both unused
backward values remain 15.
The guaranteed profile is Main Profile/Main Level 4:2:0 frame and field
pictures in progressive or interlaced sequences. Existing correctly
implemented syntax extensions, including 11-bit
intra DC precision, remain accepted but are not newly claimed as Main Profile.

Progressive P frame pictures reuse the same syntax and predictor machinery while
keeping macroblock-mode parsing, reference ownership, prediction kernels, and
error-concealment policy in separate modules. See
`docs/MPEG2_PROGRESSIVE_P_PICTURES.md`.

Progressive B pictures decode forward syntax before backward syntax, commit both
direction updates only after the full macroblock succeeds, and keep skipped
macroblocks from modifying either bank. A skipped B macroblock inherits the
previous explicit inter direction and current vector values. See
`docs/MPEG2_PROGRESSIVE_B_PICTURES.md`.

## Transaction and memory boundary

Motion parsing uses a private reader and a draft PMV state. A complete
horizontal component, vertical component, reconstruction, and any required
marker must all succeed before the caller commits the returned bit offset and
PMV state. VLC errors name the VLC start, fixed-width truncation names the first
unread position, and a zero marker names the marker bit itself.

The motion path allocates no memory. It uses fixed-size signed vector and PMV
values, performs checked integer conversions, and is independent of frame
storage and platform I/O. Slice entry resets all PMVs. Intra macroblocks without
concealment also reset PMVs; concealment-carrying intra macroblocks instead
commit the reconstructed forward PMV.

Independent tests transcribe literal Table B.10 codewords and construct slice
syntax without calling production encoders or tables. No executable oracle or
external codec source is used for this stage.
