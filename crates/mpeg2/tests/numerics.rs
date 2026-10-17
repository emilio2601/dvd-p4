// Numerical oracles use independent literal values and direct mathematical references.
// Optimized-versus-scalar kernel checks also run in the library tests.

mod support;

#[path = "numerics/idct.rs"]
mod idct;
#[path = "numerics/intra_blocks.rs"]
mod intra_blocks;
#[path = "numerics/intra_reconstruction.rs"]
mod intra_reconstruction;
#[path = "numerics/inverse_quantization.rs"]
mod inverse_quantization;
