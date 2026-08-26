# Progressive Main Profile/Main Level sequence fixture

This fixture is independently hand-assembled from ITU-T H.262 (02/2000),
clauses 6.2.2.1 and 6.2.2.3. It is not generator or decoder output and does not
use production tables or packing code.

The file `../streams/sequence-main-progressive.hex` is a whitespace-separated
hex encoding of the elementary-stream bytes. Its sequence header has these
fields in syntax order:

```text
horizontal_size_value          0010 1101 0000  (720)
vertical_size_value            0010 0100 0000  (576)
aspect_ratio_information       0011             (16:9)
frame_rate_code                0011             (25 fps)
bit_rate_value                 000011101010011000 (15000)
marker_bit                     1
vbv_buffer_size_value          0001110000       (112)
constrained_parameters_flag    0
load_intra_quantiser_matrix    0
load_non_intra_quantiser_matrix 0
```

The following sequence extension contains identifier 1, indication `0x48`
(Main Profile/Main Level), `progressive_sequence` 1, `chroma_format` 1 (4:2:0),
zero size/rate extensions, marker bit 1, and zero VBV/frame-rate extensions.
A sequence-end code closes the parser-only fixture; no picture syntax is
present and the fixture must never be used as a decodable video stream.
