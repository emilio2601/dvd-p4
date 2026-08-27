# Progressive B-picture fixtures

`progressive-b-16x16-ibbp.hex` is independently hand-packed from ITU-T
H.262 (02/2000), second edition. No production codec table or external codec
source was used. The relevant syntax and reconstruction rules are clauses
6.1.1.11, 6.2.3 through 6.2.6, 6.3.9 through 6.3.18, 7.2, 7.6.2 through
7.6.8, Figure 7-11, and Annex B Tables B.1, B.4, B.9, B.10, and B.14.

The fixture retains the independently packed sequence and neutral I0 picture
from `intra-16x16-gray.hex`, removes its `sequence_end_code`, and appends these
literal syntax elements:

- P3: forward `f_code` 1/1, Table B.3 forward/no-pattern mode `001`, and two
  zero `motion_code` values.
- B1: forward and backward `f_code` 1/1, Table B.4 bidirectional/no-pattern
  mode `10`, and four zero `motion_code` values in forward-then-backward order.
- B2: the same B coding extension, Table B.4 backward/no-pattern mode `010`,
  and two zero backward `motion_code` values.
- `sequence_end_code`, which flushes the delayed P3 anchor.

All pictures are progressive 4:2:0 frame pictures with
`frame_pred_frame_dct=1`, `chroma_420_type=1`, and `progressive_frame=1`.
Every predicted macroblock has zero residual. Therefore every visible sample
is independently expected to remain 128. The coded order is `I0 P3 B1 B2` and
H.262 clause 6.1.1.11 requires presentation order `I0 B1 B2 P3`.

The stream digest, per-picture digest, concatenated presentation-output digest,
and exact literal expectations are recorded in its schema-3 manifest. The
fixture is exercised as whole input, at every two-way split, through the
automatic start-code/random partition suite, through prefix truncations, and
through the generated fuzz corpus.
