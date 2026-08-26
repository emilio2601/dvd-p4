# MPEG-2 intra quantizer scale mappings

## Normative basis

This slice is derived from **ITU-T Recommendation H.262 (02/2000), second
edition**, clauses 6.2.3.1, 6.3.10, and 7.4.2 through 7.4.5, especially Table
7-6. The official publication remains external:
<https://www.itu.int/rec/T-REC-H.262-200002-S/en>.

The picture-coding-extension flag `q_scale_type` selects one of two mappings
from each non-zero five-bit `quantiser_scale_code` to the arithmetic scale used
for AC inverse quantization. Type zero maps linearly to twice the code. Type one
uses the 32-entry non-linear mapping in Table 7-6, providing unit steps at the
low end and progressively larger steps through scale 112.

The selected mapping is fixed for a picture. Slice headers provide the initial
code and intra macroblocks may replace it; every effective code is mapped with
the picture's selected type. The existing zero-code syntax rejection and
five-bit bounds remain unchanged.

## Kernel and state boundary

The active-picture state stores one two-variant enum. Slice reconstruction
passes it alongside the immutable raster-order intra matrix to the portable
scalar inverse-quantization kernel. DC reconstruction remains independent of
both controls. The mapping adds no allocation, I/O, unsafe code, or
platform-specific behavior, and future optimized kernels must match the scalar
result for every code, coefficient sign, saturation boundary, and mismatch
case.
