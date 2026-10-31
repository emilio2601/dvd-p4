use core::arch::aarch64::{
    uint8x8_t, vaddl_u8, vaddq_s16, vaddq_u16, vld1_u8, vld1q_s16, vmovl_u8, vqmovun_s16,
    vreinterpretq_s16_u16, vrhadd_u8, vrshrn_n_u16, vst1_u8,
};
use dvd_p4_mpeg2::{MotionCompensationKernel, PredictionBlock, SpatialBlock};

pub(crate) struct NeonMotionCompensation;

impl MotionCompensationKernel for NeonMotionCompensation {
    fn predict(&mut self, destination: &mut [u8], reference: &[u8], block: PredictionBlock) {
        self.predict_strided(destination, block.stride, reference, block, false);
    }

    fn predict_strided(
        &mut self,
        destination: &mut [u8],
        stride: usize,
        reference: &[u8],
        block: PredictionBlock,
        average: bool,
    ) {
        assert!(matches!(block.width, 8 | 16));
        for row in 0..block.height {
            let start = block.destination_origin + row * stride;
            let output = &mut destination[start..start + block.width];
            for (column, chunk) in output.as_chunks_mut::<8>().0.iter_mut().enumerate() {
                let predicted = prediction(reference, block, row, column * 8);
                // SAFETY: NEON is required by this module; chunk has eight bytes.
                unsafe {
                    let value = if average {
                        vrhadd_u8(predicted, vld1_u8(chunk.as_ptr()))
                    } else {
                        predicted
                    };
                    vst1_u8(chunk.as_mut_ptr(), value);
                }
            }
        }
    }

    fn average(
        &mut self,
        destination: &mut [u8],
        forward_reference: &[u8],
        forward: PredictionBlock,
        backward_reference: &[u8],
        backward: PredictionBlock,
    ) {
        assert!(matches!(forward.width, 8 | 16));
        assert_eq!(
            (forward.width, forward.height),
            (backward.width, backward.height)
        );
        for row in 0..forward.height {
            let start = forward.destination_origin + row * forward.stride;
            let output = &mut destination[start..start + forward.width];
            for (column, chunk) in output.as_chunks_mut::<8>().0.iter_mut().enumerate() {
                let a = prediction(forward_reference, forward, row, column * 8);
                let b = prediction(backward_reference, backward, row, column * 8);
                // SAFETY: NEON is required by this module; chunk has eight bytes.
                unsafe {
                    vst1_u8(chunk.as_mut_ptr(), vrhadd_u8(a, b));
                }
            }
        }
    }

    fn add_residual_block(
        &mut self,
        destination: &mut [u8],
        origin: usize,
        stride: usize,
        residual: &SpatialBlock,
    ) {
        for (row, samples) in residual.samples.as_chunks::<8>().0.iter().enumerate() {
            let start = origin + row * stride;
            let output = &mut destination[start..start + 8];
            // SAFETY: both slices contain eight elements. H.262 residuals are
            // in [-256, 255], so adding an unsigned pixel fits signed i16.
            unsafe {
                let pixels = vreinterpretq_s16_u16(vmovl_u8(vld1_u8(output.as_ptr())));
                let sum = vaddq_s16(pixels, vld1q_s16(samples.as_ptr()));
                vst1_u8(output.as_mut_ptr(), vqmovun_s16(sum));
            }
        }
    }
}

#[inline]
fn prediction(reference: &[u8], block: PredictionBlock, row: usize, column: usize) -> uint8x8_t {
    let start = block.source_origin + row * block.stride + column;
    // Each load uses a bounds-checked eight-byte slice. In particular, an
    // eight-pixel chroma block never causes a sixteen-byte overread.
    let load = |offset| {
        let bytes = &reference[offset..offset + 8];
        // SAFETY: NEON is required by this module; bytes contains eight bytes.
        unsafe { vld1_u8(bytes.as_ptr()) }
    };
    let a = load(start);
    // SAFETY: these intrinsics operate only on initialized NEON registers.
    unsafe {
        match (block.half_horizontal, block.half_vertical) {
            (false, false) => a,
            (true, false) => vrhadd_u8(a, load(start + 1)),
            (false, true) => vrhadd_u8(a, load(start + block.stride)),
            (true, true) => {
                let top = vaddl_u8(a, load(start + 1));
                let bottom = vaddl_u8(load(start + block.stride), load(start + block.stride + 1));
                // H.262 diagonal interpolation is (a+b+c+d+2)>>2, not
                // a cascade of rounded two-sample averages.
                vrshrn_n_u16::<2>(vaddq_u16(top, bottom))
            }
        }
    }
}
