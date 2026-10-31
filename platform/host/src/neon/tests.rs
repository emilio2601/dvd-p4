use super::{NeonInverseDct, NeonMotionCompensation, NeonQ15InverseDct};
use dvd_p4_mpeg2::ScalarQ15InverseDct;
use dvd_p4_mpeg2::{
    InverseDctKernel, InverseQuantizedIntraBlock, InverseQuantizedNonIntraBlock,
    MotionCompensationKernel, PredictionBlock, ScalarInverseDct, ScalarMotionCompensation,
    SpatialBlock,
};

fn next(state: &mut u32) -> u32 {
    *state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    *state
}

fn assert_idct(coefficients: [i16; 64]) {
    let intra = InverseQuantizedIntraBlock { coefficients };
    assert_eq!(
        NeonInverseDct.transform_intra(&intra),
        ScalarInverseDct.transform_intra(&intra)
    );
    assert_eq!(
        NeonQ15InverseDct.transform_intra(&intra),
        ScalarQ15InverseDct.transform_intra(&intra)
    );
    let inter = InverseQuantizedNonIntraBlock { coefficients };
    assert_eq!(
        NeonQ15InverseDct.transform_non_intra(&inter),
        ScalarQ15InverseDct.transform_non_intra(&inter)
    );
    assert_eq!(
        NeonInverseDct.transform_non_intra(&inter),
        ScalarInverseDct.transform_non_intra(&inter)
    );
}

#[test]
fn idct_matches_scalar_contracts_for_sparse_dense_and_extreme_blocks() {
    let mut state = 0x1234_5678;
    for count in [1, 2, 4, 8, 16, 32, 64] {
        for _ in 0..256 {
            let mut coefficients = [0; 64];
            for _ in 0..count {
                let index = (next(&mut state) >> 24) as usize % 64;
                coefficients[index] = i16::try_from(next(&mut state) % 4096).unwrap() - 2048;
            }
            assert_idct(coefficients);
        }
    }
    // Small dense coefficients keep outputs away from clipping, so rounding
    // and sign errors cannot hide behind saturation.
    for _ in 0..512 {
        assert_idct(core::array::from_fn(|_| {
            i16::try_from(next(&mut state) % 32).unwrap() - 16
        }));
    }
    for value in [-2048, -1024, -1, 0, 1, 1024, 2047] {
        assert_idct([value; 64]);
        for index in 0..64 {
            let mut coefficients = [0; 64];
            coefficients[index] = value;
            assert_idct(coefficients);
        }
        for mismatch in [0, 1] {
            let mut coefficients = [0; 64];
            coefficients[0] = value;
            coefficients[63] = mismatch;
            let block = InverseQuantizedIntraBlock { coefficients };
            assert_eq!(
                NeonQ15InverseDct.transform_intra_dc_only(&block),
                ScalarQ15InverseDct.transform_intra_dc_only(&block)
            );
            assert_eq!(
                NeonInverseDct.transform_intra_dc_only(&block),
                ScalarInverseDct.transform_intra_dc_only(&block)
            );
        }
    }
    // Alternate signs and magnitudes independently of the production basis.
    for mask in 0..256 {
        assert_idct(core::array::from_fn(|i| {
            if mask & (1 << (i % 8)) == 0 {
                -2048
            } else {
                2047
            }
        }));
    }
}

fn plan(
    width: usize,
    height: usize,
    stride: usize,
    phase: usize,
    offset: usize,
) -> PredictionBlock {
    PredictionBlock {
        destination_origin: 3,
        source_origin: offset,
        stride,
        width,
        height,
        half_horizontal: phase & 1 != 0,
        half_vertical: phase & 2 != 0,
    }
}

fn source(block: PredictionBlock, state: &mut u32) -> Vec<u8> {
    let len = block.source_origin
        + (block.height - 1 + usize::from(block.half_vertical)) * block.stride
        + block.width
        + usize::from(block.half_horizontal);
    (0..len).map(|_| next(state).to_le_bytes()[3]).collect()
}

#[test]
fn motion_matches_scalar_for_all_phases_strides_and_edges() {
    let mut state = 0x9abc_def0;
    for width in [8, 16] {
        for height in [1, 4, 8, 16] {
            for stride in [width + 1, 40, 80] {
                for offset in [0, 1, 7, 15] {
                    for phase in 0..4 {
                        let forward = plan(width, height, stride, phase, offset);
                        let a = source(forward, &mut state);
                        let len = 3 + (height - 1) * stride + width;
                        let mut scalar = vec![0xa5; len];
                        let mut neon = scalar.clone();
                        ScalarMotionCompensation.predict(&mut scalar, &a, forward);
                        NeonMotionCompensation.predict(&mut neon, &a, forward);
                        assert_eq!(neon, scalar);
                        for backward_phase in 0..4 {
                            let backward =
                                plan(width, height, stride + 3, backward_phase, offset + 1);
                            let b = source(backward, &mut state);
                            ScalarMotionCompensation.average(
                                &mut scalar,
                                &a,
                                forward,
                                &b,
                                backward,
                            );
                            NeonMotionCompensation.average(&mut neon, &a, forward, &b, backward);
                            assert_eq!(neon, scalar);
                        }
                        for average in [false, true] {
                            let destination_stride = width + 5;
                            let len = 3 + (height - 1) * destination_stride + width;
                            let mut scalar = vec![0xa5; len];
                            let mut neon = scalar.clone();
                            ScalarMotionCompensation.predict_strided(
                                &mut scalar,
                                destination_stride,
                                &a,
                                forward,
                                average,
                            );
                            NeonMotionCompensation.predict_strided(
                                &mut neon,
                                destination_stride,
                                &a,
                                forward,
                                average,
                            );
                            assert_eq!(neon, scalar);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn diagonal_rounding_and_residual_saturation_match_scalar() {
    // All combinations of tap remainders exercise the diagonal rounding ties.
    let block = plan(8, 1, 10, 3, 0);
    for pattern in 0_u16..256 {
        let mut source = vec![0; 19];
        for (tap, shift) in [(0, 0), (1, 2), (10, 4), (11, 6)] {
            source[tap] = u8::try_from((pattern >> shift) & 3).unwrap();
        }
        let mut scalar = [0; 11];
        let mut neon = scalar;
        ScalarMotionCompensation.predict(&mut scalar, &source, block);
        NeonMotionCompensation.predict(&mut neon, &source, block);
        assert_eq!(neon, scalar);
    }
    for value in [-256, -255, -1, 0, 1, 254, 255] {
        for pixel in [0, 1, 127, 254, 255] {
            let residual = SpatialBlock {
                samples: [value; 64],
            };
            let mut scalar = vec![pixel; 3 + 7 * 19 + 8];
            let mut neon = scalar.clone();
            ScalarMotionCompensation.add_residual_block(&mut scalar, 3, 19, &residual);
            NeonMotionCompensation.add_residual_block(&mut neon, 3, 19, &residual);
            assert_eq!(neon, scalar);
        }
    }
}

#[test]
#[ignore = "manual release kernel timing on the target CPU"]
fn kernel_timings() {
    use std::{hint::black_box, time::Instant};
    let mut state = 42;
    for density in [0, 2, 8, 32, 64] {
        let blocks: Vec<_> = (0..256)
            .map(|_| {
                let mut coefficients = [0; 64];
                for _ in 0..density {
                    let index = next(&mut state).to_le_bytes()[3] as usize % 64;
                    coefficients[index] = i16::try_from(next(&mut state) % 4096).unwrap() - 2048;
                }
                InverseQuantizedIntraBlock { coefficients }
            })
            .collect();
        let run = |kernel: &mut dyn InverseDctKernel| {
            let start = Instant::now();
            for _ in 0..256 {
                for block in &blocks {
                    black_box(kernel.transform_intra(black_box(block)));
                }
            }
            start.elapsed()
        };
        let scalar = run(&mut ScalarInverseDct);
        let neon = run(&mut NeonInverseDct);
        let q15 = run(&mut NeonQ15InverseDct);
        eprintln!(
            "Q15 density={density} q22={neon:?} q15={q15:?} speedup={:.2}",
            neon.as_secs_f64() / q15.as_secs_f64()
        );
        eprintln!(
            "IDCT density={density} scalar={scalar:?} neon={neon:?} speedup={:.2}",
            scalar.as_secs_f64() / neon.as_secs_f64()
        );
    }
    for phase in 0..4 {
        let block = plan(16, 16, 40, phase, 1);
        let a = source(block, &mut state);
        let b = source(block, &mut state);
        let mut output = vec![0; 3 + 15 * 40 + 16];
        let mut run = |kernel: &mut dyn MotionCompensationKernel| {
            let start = Instant::now();
            for _ in 0..100_000 {
                kernel.average(
                    black_box(&mut output),
                    black_box(&a),
                    black_box(block),
                    black_box(&b),
                    black_box(block),
                );
            }
            start.elapsed()
        };
        let scalar = run(&mut ScalarMotionCompensation);
        let neon = run(&mut NeonMotionCompensation);
        eprintln!(
            "motion phase={phase} scalar={scalar:?} neon={neon:?} speedup={:.2}",
            scalar.as_secs_f64() / neon.as_secs_f64()
        );
    }
}

#[test]
fn incremental_neon_decode_matches_scalar_generated_streams() {
    for fixture in [
        include_str!("../../../../testdata/generated/streams/intra-16x16-custom-matrix.hex"),
        include_str!("../../../../testdata/generated/streams/progressive-p-32x32-motion.hex"),
        include_str!("../../../../testdata/generated/streams/progressive-b-16x16-ibbp.hex"),
        include_str!("../../../../testdata/generated/streams/field-p-p-dual-prime-16x32.hex"),
    ] {
        let bytes: Vec<_> = fixture
            .split_ascii_whitespace()
            .map(|s| u8::from_str_radix(s, 16).unwrap())
            .collect();
        let mut expected = Vec::new();
        let idct = ScalarQ15InverseDct;
        let mut reference = dvd_p4_mpeg2::Mpeg2Decoder::new_profiled_with_idct(
            dvd_p4_mpeg2::DecodeLimits::default(),
            crate::HostFrameStore,
            dvd_p4_mpeg2::NoopDecodeProfiler,
            idct,
        );
        let mut remaining = bytes.as_slice();
        loop {
            let progress = reference.step(remaining).unwrap();
            remaining = &remaining[progress.consumed..];
            match progress.status {
                dvd_p4_mpeg2::DecodeStatus::Event(dvd_p4_mpeg2::VideoEvent::Frame(picture)) => {
                    expected.push(picture.frame.as_ref().to_vec());
                }
                dvd_p4_mpeg2::DecodeStatus::Event(_) => (),
                dvd_p4_mpeg2::DecodeStatus::NeedInput => break,
                dvd_p4_mpeg2::DecodeStatus::NeedFrame(_) => {
                    panic!("host frame allocation unavailable")
                }
            }
        }
        loop {
            match reference.finish_step().unwrap() {
                dvd_p4_mpeg2::FinishProgress::Event(dvd_p4_mpeg2::VideoEvent::Frame(picture)) => {
                    expected.push(picture.frame.as_ref().to_vec());
                }
                dvd_p4_mpeg2::FinishProgress::Event(_) => (),
                dvd_p4_mpeg2::FinishProgress::Finished => break,
                dvd_p4_mpeg2::FinishProgress::NeedFrame(_) => {
                    panic!("host frame allocation unavailable")
                }
            }
        }
        let mut actual = Vec::new();
        let mut emit = |event| {
            if let dvd_p4_mpeg2::VideoEvent::Frame(picture) = event {
                let picture: crate::HostDecodedFrame = picture;
                actual.push(picture.frame.as_ref().to_vec());
            }
            Ok(())
        };
        let mut decoder = crate::IncrementalVideoDecoder::default();
        for chunk in bytes.chunks(13) {
            decoder.push(chunk, &mut emit).unwrap();
        }
        decoder.finish(&mut emit).unwrap();
        assert!(!expected.is_empty());
        assert_eq!(actual, expected);
    }
}
