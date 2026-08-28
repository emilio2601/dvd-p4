# MPEG-2 field pictures

## Status and scope

This note records the accepted design for Main Profile/Main Level 4:2:0 field
pictures in an interlaced sequence. Field-picture stages M1 through M4 are
implemented, including intact-stream field concealment-vector syntax.
Damaged-stream recovery remains an explicit unsupported subset boundary;
frame-picture dual-prime is covered by the interlaced-frame design note.

The complete-frame API remains the public boundary. Two coded field pictures
are reconstructed into one frame, frozen once, and published as one
`VideoEvent::Frame`. The first field is private assembly state: it is never
frozen, emitted, or installed as a complete I/P anchor.

The implementation is staged deliberately:

1. field-picture M1: I/I pairs and complete-frame assembly;
2. field-picture M2: simple P/B field prediction, including second-field
   self-reference;
3. field-picture M3: 16x8 motion compensation; and
4. field-picture M4: dual-prime prediction.

The stages in this note are separate from the repository-wide milestones in
`docs/PLAN.md`.

## Normative basis

The design is derived from **ITU-T Recommendation H.262 (02/2000), second
edition**, clauses 3.20 through 3.24, 3.26, 3.45, 3.54, 3.57, 3.64, 3.67,
3.74, 3.90, 3.95, 3.108 through 3.111, 3.118, and 3.131; 6.1.1.1,
6.1.1.3 through 6.1.1.8, 6.1.1.11, 6.1.2, and 6.1.3; 6.2.2,
6.2.3 through 6.2.5.2; 6.3.3, 6.3.9, 6.3.10, and 6.3.16 through
6.3.17.3; 7.1, 7.6.1, 7.6.2, 7.6.3.5 through 7.6.3.8, and 7.6.4 through
7.6.7.4; 7.12; and clause 8.

The controlling tables are Tables 6-14, 6-17, 6-18, 7-10 through 7-14, and
8-5, plus Annex B Tables B.2 through B.4, B.10, and B.11. Annex B forms an
integral part of the Recommendation. Annex E Tables E.8, E.15, and E.16 are
useful profile summaries, but Annex E is informative and clause 8 takes
precedence. The publication remains external:
<https://www.itu.int/rec/T-REC-H.262-200002-S/en>.

The requested definition range 3.20 through 3.23 is not sufficient by itself:
3.24 defines a coded picture, while the later definitions distinguish fields,
frames, reconstructed pictures, and reference fields and frames. The cross
reference in 3.97 to the coded-picture definition at 3.21 is an editorial
error; that definition is at 3.24.

## Coded-frame rules

Field pictures occur as adjacent pairs and together form one coded frame. A
pair contains one top and one bottom field in either order. Their coded order
is their output order within the frame.

| First field | Second field | Complete coded-frame kind |
| --- | --- | --- |
| I | I | I |
| I | P | I |
| P | P | P |
| B | B | B |

Every other ordered coding-type pair is invalid. Two fields of the same parity
are invalid. A frame picture cannot close a pending field pair.

Frame pictures and field-picture pairs may be mixed in an interlaced sequence.
A progressive sequence contains only frame pictures. A repeat sequence header
shall not precede the second field. A GOP header, sequence end, new sequence,
or format change is also a complete-frame boundary and cannot split a pair.
Clean EOF after a complete pair follows the repository's documented implicit
sequence-boundary policy; EOF after one field is an incomplete-pair error.

For ordinary pictures, both fields carry the same `temporal_reference`. The
display-order increment and GOP reset rules are defined by 6.3.9. A low-delay
big picture is the normative exception: VBV re-examination may make the two
field values differ. Pair recognition therefore uses adjacency, parity, and
coding-type legality rather than treating temporal-reference equality as the
sole pair key. Strict big-picture validation requires the clause C.7 VBV value
`K`; a decoder that does not implement it must not reject every unequal
low-delay pair as corrupt.

## Complete-frame types and output

The intended public model is equivalent to:

```text
FieldParity = Top | Bottom

CodedPictureInfo {
    picture_header,
    picture_coding_extension,
    coded_range,
    reconstruction_diagnostics,
}

CodedFrameSyntax =
    Frame { picture: CodedPictureInfo }
  | Fields { first: CodedPictureInfo, second: CodedPictureInfo }

DecodedFrame {
    kind: CodedFrameKind,
    syntax: CodedFrameSyntax,
    frame: SharedFrame,
    cadence: PresentationCadence,
}

VideoEvent::Frame(DecodedFrame)
```

Names and field grouping may be refined during implementation, but the
semantic boundary is fixed: public output describes a complete coded frame,
not whichever coded picture happened to finish most recently. Ambiguous
legacy fields should not be retained merely for compatibility.

`CodedPictureInfo` is preserved independently for both field pictures. At a
minimum this keeps each picture's temporal reference, picture coding type,
VBV delay, parity, four `f_code` values, intra DC precision, concealment flag,
quantizer-scale type, intra VLC selection, alternate scan selection, source
range, and reconstruction diagnostics. The pair-level kind is derived only
after validating both coding types. Metadata is lifted to frame level only
when it is genuinely common to the coded frame.

The syntax elements that are necessarily fixed for every accepted 4:2:0 field
picture are:

- `progressive_sequence == 0`;
- `picture_structure` is Top or Bottom;
- `top_field_first == 0`;
- `frame_pred_frame_dct == 0`;
- `repeat_first_field == 0`;
- `progressive_frame == 0`; and
- `chroma_420_type == 0`.

H.262 6.3.10 explicitly permits the two fields to set the four `f_code`
values, intra DC precision, concealment flag, quantizer-scale type, intra VLC
format, alternate scan, VBV delay, and temporal reference independently,
subject to the other semantic restrictions. The parser retains the
concealment flag. When it is set, reconstruction consumes the corresponding
syntax independently for each field.

## `FrameAssembler` ownership

`FrameAssembler` is a distinct private boundary between coded-picture
reconstruction and complete-frame reordering. For a field pair it owns:

- one full-frame `WritableFrame` lease;
- the first field's complete metadata and coverage result;
- the expected second parity and legal second coding types;
- the complete-frame kind derivation state; and
- no public or shared frame handle.

The same full-frame allocation is retained across both fields. The first field
writes only its parity rows. The second writes the opposite rows. Successful
completion consumes the assembler and freezes its lease exactly once. This
preserves the existing no-copy transition from unique writable ownership to a
shared immutable frame.

Separate field allocations are rejected because they require another
allocation lifetime and either a composition copy or a more complicated
non-contiguous public frame. An assembler backed by an additional full-frame
buffer is also rejected. The accepted assembler is an ownership and validation
boundary around the one existing candidate allocation.

The decoder's normal bound remains two complete I/P anchors plus one writable
candidate. `FrameAssembler` adds only bounded metadata and prediction scratch.
As before, output or display owners that retain shared frames may require
additional host references or PSRAM slots, but field pairing itself does not
increase the codec's live-frame count.

## Safe second-field self-reference

The second P field may predict from the completed first field of its own frame.
That exception does not make the candidate a complete anchor.

Rust borrowing is kept scoped with fixed-size prediction scratch. For a
second-field macroblock, the prediction path first borrows the required
reference samples immutably, including first-field rows in the candidate, and
materializes the bounded prediction block in scratch. That immutable borrow
ends before the decoder borrows the candidate mutably to add residuals and
write opposite-parity destination rows. No whole field is copied, and no
simultaneous shared and mutable borrow of the frame allocation escapes the
prediction operation.

The same pattern extends to 16x8 and dual-prime: form the required prediction
region or regions in bounded scratch, end source borrows, combine if needed,
then commit the destination. Architecture-specific acceleration must preserve
this reference behavior and remain checked against the scalar path.

## Assembly state machine

| State | Input or result | Action | Next state |
| --- | --- | --- | --- |
| Idle | Valid frame-picture header | Use the ordinary one-picture candidate path | Active frame picture |
| Idle | Valid first field header | Allocate one full-frame lease and create `FrameAssembler` | Active first field |
| Active first field | Complete syntax, reconstruction, and coverage | Retain the writable lease and first metadata; do not freeze or publish | Awaiting second field |
| Active first field | Any failure | Discard the private lease and draft state | Failed |
| Awaiting second field | Opposite parity and legal coding type | Start the second field in the retained lease | Active second field |
| Awaiting second field | Same parity, illegal type, frame picture, GOP, sequence/format boundary, sequence end, or EOF | Report an incomplete or malformed pair at the controlling input position; discard the lease | Failed |
| Active second field | Complete syntax, reconstruction, and coverage | Build complete syntax/cadence, freeze once, then apply complete-frame output and anchor rules | Idle |
| Active second field | Any failure | Discard both fields and the private lease; do not freeze, emit, or mutate anchors | Failed |

Allocation happens once, before reconstructing the first field. There is no
second-field allocation decision. Slice and macroblock parsing retain the
existing draft-then-commit rule; a failed macroblock does not commit partial
predictor or quantizer state. Pixels already written into the private candidate
may be abandoned because the allocation is never exposed.

## Reference selection

| Current picture | Permitted temporal sources |
| --- | --- |
| I field | None; concealment vectors do not form normal predictions |
| First P field | Fields of the most recent complete I/P reference frame, selected by the macroblock |
| Second P field of P/P | Current first field plus the applicable field of the previous complete I/P frame |
| Second P field of I/P | Current first I field only, enforced by 7.6.3.5 |
| Either B field | Fields from the two most recent complete I/P reference frames, subject to the active forward/backward directions |

For a second P field, the current first field is the opposite-parity reference;
the older complete anchor supplies the same-parity reference. Field-based and
16x8 vectors select a field with `motion_vertical_field_select`, so absence of
an older reference is diagnosed only when an actual or implied prediction
uses it. Dual-prime uses both parity sources.

An I/P pair is fully reconstructable at sequence start without an older
anchor. A P/P pair can also avoid an older anchor if its first P field is intra
and every second-field prediction selects the current first field. H.262
allows a leading P picture whose unavailable references make reconstruction
not fully defined; the decoder may report `ReferenceUnavailable` when the
stream actually selects such a source, but should not mislabel the leading P
header itself as a forbidden syntax value.

For an I/P pair, 7.6.3.5 forbids all second-field forms that could select an
older reference: no non-intra macroblock without an explicit forward vector,
no dual-prime, no same-parity field selection, and no skipped macroblock.

B fields never read the current half-complete candidate. They select only
complete past or future reference frames; whether those frames were encoded as
frame pictures or field-picture pairs is irrelevant. The complete B/B frame is
emitted without becoming an anchor.

I/P anchor rotation and B-frame presentation reordering occur only after a
complete frame picture or successful field pair. Reordering never operates on
an individual field picture.

## Geometry and motion modes

For an interlaced sequence, H.262 6.3.3 defines:

```text
mb_width = ceil(horizontal_size / 16)
field_picture_mb_height = ceil(vertical_size / 32)
frame_picture_mb_height = 2 * ceil(vertical_size / 32)
```

A field-picture macroblock covers 16 by 16 luminance samples in field
coordinates. Its successive rows map to alternating rows of the full-frame
allocation. In 4:2:0 each reconstructed field has half the frame's luminance
lines, and the frame luminance height is divisible by four. Each field is
coverage-checked independently over `mb_width * field_picture_mb_height`.
Main Profile uses the restricted slice structure in clause 8/Table 8-5, so
every macroblock of both fields must be enclosed in a slice.

Table 6-18 defines the two-bit `field_motion_type`:

| Value | Mode | Stage |
| --- | --- | --- |
| `00` | Reserved | Always reject |
| `01` | Field-based, one vector per active direction | M2 |
| `10` | 16x8, upper and lower vectors per active direction | M3 |
| `11` | Dual-prime | M4, P forward prediction only |

16x8 is valid only in field pictures. It may be used by P and B macroblocks
and carries separate reference selection and vectors for the upper and lower
16x8 luminance regions.

Dual-prime is valid only in P pictures with forward prediction and only when no
B picture lies between the predicted and reference fields or frames. One
same-parity vector and a small differential vector derive the opposite-parity
vector using Tables 7-11 and 7-12; the two predictions are averaged. It remains
forbidden in the P field of an I/P pair.

For field pictures the Table 7-12 multiplier is one. Each derived component is
the encoded component divided by two with nearest-half rounding away from zero,
then its `dmvector` is added; the vertical component additionally adds `e = -1`
for a top destination and `e = +1` for a bottom destination. Table B.11 codes
`dmvector` values zero, plus one, and minus one. The same-parity prediction uses
the older complete anchor. For a second P field, the opposite-parity prediction
uses the current private first field; otherwise it uses the older complete
anchor. Both predictions are formed in fixed scratch and averaged before the
destination is written, and both forward PMV slots inherit the encoded vector.

The implementation accepts M1 through M4 for field pictures. It records
dual-prime use on the completed P anchor and rejects a following intervening B
picture at that B picture's coding type before allocation. I/P and B-field
dual-prime values are malformed at `field_motion_type`; absence of the older
same-parity anchor is reported at that same controlling field before vector
syntax is consumed.

When `concealment_motion_vectors` is set, every intra macroblock carries one
implicit field-based forward vector followed by a marker bit. No
`field_motion_type` is transmitted; `motion_vertical_field_select`, horizontal
and vertical motion-vector syntax, and the marker remain present. The intact
decoder reconstructs the vector to maintain both forward PMV slots, validates
the marker transactionally, and then discards the selector and vector. It does
not select a reference, form a prediction, change intra samples, or attempt
damaged-stream recovery. H.262 clause 7.6.3.9 leaves the recovery algorithm to
the decoder.

## Presentation cadence

A field pair has exactly two field periods because `repeat_first_field` is
zero. Its first output parity comes from the first coded field's
`picture_structure`, not from `top_field_first`.

Clause 7.1 pairs reconstructed fields into frames and then reorders complete
frames according to 6.1.1.11. Clause 7.12 subsequently outputs an interlaced
frame as fields and requires global top/bottom alternation. Cadence validation
therefore runs in presentation order after complete-frame reordering. Internal
opposite parity is necessary but does not by itself prove that a pair follows
the preceding displayed frame legally. Mixed frame pictures and field pairs
share the same presentation-order parity tracker.

The public `DecodedFrame` carries the complete two-field cadence. Deinterlacing,
bobbing, and physical display timing remain consumer policy.

## Validation positions and diagnostics

Bit positions below are zero-based from the first bit of the applicable start
code and identify fixed controlling fields:

| Syntax element | Bit range |
| --- | --- |
| `temporal_reference` in `picture_header()` | 32 through 41 |
| `picture_coding_type` in `picture_header()` | 42 through 44 |
| `picture_structure` in `picture_coding_extension()` | 54 through 55 |
| `top_field_first` | 56 |
| `frame_pred_frame_dct` | 57 |
| `repeat_first_field` | 62 |
| `chroma_420_type` | 63 |
| `progressive_frame` | 64 |

The actual extension start is retained because extensions occur at variable
stream positions. `field_motion_type` and `motion_vertical_field_select` have
no fixed picture-relative positions: macroblock type is a VLC and optional
fields precede them. The bit reader records their positions immediately before
consumption.

Diagnostics distinguish at least:

- reserved or unsupported picture structure and motion mode;
- illegal pair coding types, parity, or ordinary temporal reference;
- field-only flag violations at the flag's bit;
- incomplete pair at the intervening boundary or EOF position;
- unavailable selected reference at the field-select bit, implied-mode
  controlling symbol, or skipped address;
- overlap, gap, or out-of-range macroblock coverage in either field; and
- allocation, truncation, reconstruction, and freeze failures.

The decoder stops at the first corrupt or unsupported symbol. No damaged-stream
concealment is added by this work.

## Transaction and boundary rules

The assembler is the transaction boundary for the pair. Until both fields
succeed:

- there is no shared handle and no frame event;
- the candidate is absent from past/future anchor selection;
- delayed output and cadence state are unchanged;
- an accepted boundary cannot flush the first field; and
- a second-field failure discards the entire candidate.

After successful second-field coverage, complete syntax and every cadence or
reference condition decidable in the current presentation-order state run
before `freeze`. A single freeze produces the immutable frame. Only then may
the decoder emit a B frame, install or rotate an I/P anchor, flush a delayed
anchor, or advance presentation cadence. A non-low-delay I/P anchor must be
frozen before later B frames can use it, so its eventual presentation cadence
is checked when the preceding reordered frames become known; the next writable
candidate is not frozen if that deferred check fails.

## Implementation stages

### Field-picture M1 — I/I assembly

Status: complete for the declared field-picture subset.

- Add complete-frame syntax and `FrameAssembler` state.
- Reconstruct both I fields into one lease with independent metadata and
  coverage.
- Validate pairing, boundaries, parity, temporal reference, flags, and cadence.
- Freeze and publish exactly once after the second field.

### Field-picture M2 — simple P/B fields

Status: complete for the declared field-picture subset.

- Add I/P, P/P, and B/B pairs with field-based prediction.
- Add scoped first-field self-reference through prediction scratch.
- Apply implied zero-vector and skipped-field rules.
- Keep B references and anchor reordering at complete-frame granularity.

This is the first broadly useful field-picture stage. It supplies ordinary
field-coded anchors and B frames without the additional vector cardinality and
arithmetic of later modes.

### Field-picture M3 — 16x8

Status: complete for the declared field-picture subset.

- Add the second vector and field-select set for each active direction.
- Form independent upper and lower prediction regions.
- Extend bounds, PMV, truncation, and chunk-invariance coverage.

M1 through M3 provide the preferred practical coverage/risk point for common
interlaced material. M4 remains isolated in its own scalar syntax, derivation,
and averaging path.

### Field-picture M4 — dual-prime

Status: complete for field pictures in the declared subset.

- Differential-vector VLC handling and Tables 7-11/7-12 arithmetic are scalar
  and specification-indexed.
- P-only, forward-only, no-intervening-B, and I/P restrictions fail before an
  invalid candidate can be allocated or frozen.
- Both parity orders, all Table B.11 values, signed half rounding, PMV carry,
  missing references, second-field truncation, and exact black-box parity are
  covered by independent fixtures.

### Field-picture concealment-vector syntax

Status: complete for intact I, P, and B field pictures.

- Field selection, forward vector reconstruction, PMV continuity, and the
  trailing marker are consumed without reference access or prediction.
- Both field parities and I/I, P/P, and B/B paths are chunk-invariant.
- Marker failure is positional and discards the private pair without a freeze
  or frame event.
- Actual damaged-stream resynchronization and concealment remain future policy
  work outside the strict decoder.

## Test and fuzz plan

Fixtures remain literal and independent: test builders shall not import
production VLC tables, motion arithmetic, pair classifiers, or cadence logic.
The field-picture suite covers:

- I/I, I/P, P/P, and B/B, plus every illegal ordered type pair;
- top-first and bottom-first pairs, same-parity errors, and global cadence
  transitions;
- independent legal per-field header controls and ordinary/big-picture temporal
  cases within the decoder's declared support;
- I/P and P/P sequence starts, current-first-field selection, and actual use of
  an unavailable older reference;
- field-based, 16x8, dual-prime, and syntax-only concealment vectors;
- B fields using complete anchors and attempts to select the private candidate;
- mixed frame-picture and field-pair I/P anchors;
- I/P, P/P, and B/B presentation ordering around delayed anchors;
- every split of the input and exact truncation after every symbol in the
  second field;
- overlap, gap, out-of-range, and missing final coverage in each field;
- no freeze, event, cadence advance, or anchor mutation after only the first
  field or after any second-field failure;
- exactly one freeze after a successful pair;
- deterministic first-lease allocation failure and absence of a second-field
  allocation;
- the two-anchor-plus-one-candidate codec live-frame bound; and
- scalar/optimized equivalence before any accelerated path is accepted.

Fuzz properties include chunk invariance, failure-position invariance,
transactional state after every error, and pair-state transitions across every
start-code class.

Black-box comparisons may use an existing FFmpeg executable without inspecting
its source. Each manifest records executable version, exact command, encoded
input digest, output layout, and comparison result. Real-file probes may use
lawfully available generated or personally controlled material, but commercial
media, standards inserts, and decoded derivatives are not committed.

## Normative interpretation notes

- General H.262 permits slice gaps and leaves their reconstruction undefined,
  but the accepted Main Profile restricted slice structure requires complete
  coverage.
- A leading P picture may be syntactically legal even when unavailable
  references leave samples undefined. Reference availability is checked when a
  macroblock selects a source.
- The `video_sequence()` grammar can place a GOP start before a picture, while
  the GOP semantics place it before a complete coded I-frame. A GOP start while
  a pair is pending is treated as an illegal frame boundary.
- H.262 specifies theoretical output fields and frames, not Rust ownership or
  event names. The complete-frame API and single-freeze transaction are project
  design choices that preserve the normative reconstruction and output order.
