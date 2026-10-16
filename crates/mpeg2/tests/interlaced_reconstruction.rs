extern crate alloc;

pub use dvd_p4_mpeg2::{
    AspectRatio, DecodeLimits, DecodeProfileEvent, DecodeProfileStage, DecodeProfiler, FieldParity,
    FrameLayout, FrameRate, IntraQuantizerMatrix, InverseDctKernel, NonIntraQuantizerMatrix,
    NoopDecodeProfiler, ScalarInverseDct, SequenceParameters, SpatialBlock, StreamPosition,
};

mod motion {
    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub(crate) struct MotionVector {
        pub(crate) horizontal: i16,
        pub(crate) vertical: i16,
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum MotionDirection {
        Forward,
        Backward,
    }
}

#[path = "../src/reconstruction.rs"]
#[allow(dead_code)]
mod reconstruction;

use motion::{MotionDirection, MotionVector};
use reconstruction::{
    FieldBasedFramePrediction, FieldMotion, FieldPrediction, FramePrediction,
    FramePredictionReconstructionError, InterMacroblockReconstructionError, LumaDctType,
    reconstruct_field_predicted_frame_macroblock,
    reconstruct_frame_predicted_macroblock_with_dct_type,
    reconstruct_intra_macroblock_with_dct_type,
};

fn layout() -> FrameLayout {
    FrameLayout::for_sequence(
        SequenceParameters {
            position: StreamPosition::byte(0),
            width: 32,
            height: 32,
            bit_rate_value: 1,
            vbv_buffer_size_value: 1,
            intra_quantizer_matrix: IntraQuantizerMatrix::DEFAULT,
            non_intra_quantizer_matrix: NonIntraQuantizerMatrix::DEFAULT,
            aspect_ratio: AspectRatio::Ratio4By3,
            progressive_sequence: false,
            frame_rate: FrameRate::Fps25,
            frame_rate_extension_n: 0,
            frame_rate_extension_d: 0,
            low_delay: false,
        },
        DecodeLimits::default(),
    )
    .expect("32 by 32 interlaced fixture fits")
}

const fn constant_block(sample: i16) -> SpatialBlock {
    SpatialBlock {
        samples: [sample; 64],
    }
}

fn zero_residuals() -> [SpatialBlock; 6] {
    [constant_block(0); 6]
}

fn fill_field_gradient(frame: &mut [u8], layout: FrameLayout, top_base: u8, bottom_base: u8) {
    for field_y in 0..usize::from(layout.coded_height) / 2 {
        for x in 0..usize::from(layout.coded_width) {
            frame[(2 * field_y) * layout.y_stride + x] =
                top_base.saturating_add(u8::try_from(x + 10 * field_y).unwrap_or(u8::MAX));
            frame[(2 * field_y + 1) * layout.y_stride + x] =
                bottom_base.saturating_add(u8::try_from(x + 10 * field_y).unwrap_or(u8::MAX));
        }
    }
    for (offset, top, bottom) in [
        (layout.cb_offset, top_base + 20, bottom_base + 20),
        (layout.cr_offset, top_base + 40, bottom_base + 40),
    ] {
        for field_y in 0..usize::from(layout.coded_height) / 4 {
            for x in 0..usize::from(layout.coded_width) / 2 {
                frame[offset + (2 * field_y) * layout.chroma_stride + x] =
                    top.saturating_add(u8::try_from(x + 10 * field_y).unwrap_or(u8::MAX));
                frame[offset + (2 * field_y + 1) * layout.chroma_stride + x] =
                    bottom.saturating_add(u8::try_from(x + 10 * field_y).unwrap_or(u8::MAX));
            }
        }
    }
}

#[test]
fn field_dct_places_luma_blocks_on_alternating_lines_but_keeps_chroma_frame_based() {
    let layout = layout();
    let blocks = [
        constant_block(10),
        constant_block(20),
        constant_block(30),
        constant_block(40),
        constant_block(50),
        constant_block(60),
    ];
    let mut frame = vec![0xee; layout.allocation_len()];

    reconstruct_intra_macroblock_with_dct_type(layout, &mut frame, 0, &blocks, LumaDctType::Field)
        .expect("field-DCT macroblock fits");

    for row in 0..16 {
        let expected = if row % 2 == 0 {
            [10_u8; 8].into_iter().chain([20; 8]).collect::<Vec<_>>()
        } else {
            [30_u8; 8].into_iter().chain([40; 8]).collect::<Vec<_>>()
        };
        assert_eq!(
            &frame[row * layout.y_stride..row * layout.y_stride + 16],
            expected
        );
    }
    for row in 0..8 {
        assert_eq!(frame[layout.cb_offset + row * layout.chroma_stride], 50);
        assert_eq!(frame[layout.cr_offset + row * layout.chroma_stride], 60);
    }
}

#[test]
fn frame_prediction_can_add_field_dct_residuals_without_changing_prediction_addressing() {
    let layout = layout();
    let reference = vec![100; layout.allocation_len()];
    let residuals = [
        constant_block(1),
        constant_block(2),
        constant_block(3),
        constant_block(4),
        constant_block(5),
        constant_block(6),
    ];
    let mut frame = vec![0; layout.allocation_len()];

    reconstruct_frame_predicted_macroblock_with_dct_type(
        layout,
        &mut frame,
        FramePrediction::Forward {
            reference: &reference,
            vector: MotionVector::default(),
        },
        0,
        &residuals,
        LumaDctType::Field,
    )
    .expect("zero-vector frame prediction fits");

    for row in 0..16 {
        let (left, right) = if row % 2 == 0 { (101, 102) } else { (103, 104) };
        assert_eq!(
            &frame[row * layout.y_stride..row * layout.y_stride + 8],
            &[left; 8]
        );
        assert_eq!(
            &frame[row * layout.y_stride + 8..row * layout.y_stride + 16],
            &[right; 8]
        );
    }
    assert_eq!(frame[layout.cb_offset], 105);
    assert_eq!(frame[layout.cr_offset], 106);
}

#[test]
fn field_prediction_uses_selected_parity_doubled_stride_and_truncated_chroma_vectors() {
    let layout = layout();
    let mut reference = vec![0; layout.allocation_len()];
    fill_field_gradient(&mut reference, layout, 20, 100);
    let mut frame = vec![0; layout.allocation_len()];

    reconstruct_field_predicted_frame_macroblock(
        layout,
        &mut frame,
        FieldBasedFramePrediction::Forward(FieldPrediction {
            reference: &reference,
            top: FieldMotion {
                source: FieldParity::Bottom,
                vector: MotionVector {
                    horizontal: 1,
                    vertical: 1,
                },
            },
            bottom: FieldMotion {
                source: FieldParity::Top,
                vector: MotionVector::default(),
            },
        }),
        0,
        &zero_residuals(),
        LumaDctType::Frame,
    )
    .expect("both selected field plans fit");

    assert_eq!(
        frame[0], 106,
        "four-tap half sample stays in the bottom field"
    );
    assert_eq!(
        frame[layout.y_stride], 20,
        "bottom destination selects the top field"
    );
    assert_eq!(
        frame[layout.cb_offset], 120,
        "signed luma (1,1) becomes zero-vector chroma prediction"
    );
    assert_eq!(frame[layout.cb_offset + layout.chroma_stride], 40);
    assert_eq!(frame[layout.cr_offset], 140);
    assert_eq!(frame[layout.cr_offset + layout.chroma_stride], 60);
}

#[test]
fn field_prediction_floors_negative_half_sample_positions_but_truncates_chroma_scaling() {
    let layout = layout();
    let mut reference = vec![0; layout.allocation_len()];
    fill_field_gradient(&mut reference, layout, 20, 100);
    let mut frame = vec![0; layout.allocation_len()];

    reconstruct_field_predicted_frame_macroblock(
        layout,
        &mut frame,
        FieldBasedFramePrediction::Forward(FieldPrediction {
            reference: &reference,
            top: FieldMotion {
                source: FieldParity::Top,
                vector: MotionVector {
                    horizontal: -1,
                    vertical: -1,
                },
            },
            bottom: FieldMotion {
                source: FieldParity::Bottom,
                vector: MotionVector::default(),
            },
        }),
        3,
        &zero_residuals(),
        LumaDctType::Frame,
    )
    .expect("negative half-sample vector stays within the last macroblock");

    let luma_origin = 16 * layout.y_stride + 16;
    assert_eq!(frame[luma_origin], 111);
    let cb_origin = layout.cb_offset + 8 * layout.chroma_stride + 8;
    assert_eq!(
        frame[cb_origin], 88,
        "(-1,-1) luma vector truncates to zero for 4:2:0 chroma"
    );
}

#[test]
fn field_bidirectional_prediction_interpolates_then_averages_then_adds_residual() {
    let layout = layout();
    let mut forward = vec![10; layout.allocation_len()];
    let backward = vec![12; layout.allocation_len()];
    forward[1] = 11;
    forward[2 * layout.y_stride] = 11;
    forward[2 * layout.y_stride + 1] = 12;
    let both_fields = |reference| FieldPrediction {
        reference,
        top: FieldMotion {
            source: FieldParity::Top,
            vector: MotionVector {
                horizontal: 1,
                vertical: 1,
            },
        },
        bottom: FieldMotion {
            source: FieldParity::Bottom,
            vector: MotionVector::default(),
        },
    };
    let mut frame = vec![0; layout.allocation_len()];

    reconstruct_field_predicted_frame_macroblock(
        layout,
        &mut frame,
        FieldBasedFramePrediction::Bidirectional {
            forward: both_fields(&forward),
            backward: both_fields(&backward),
        },
        0,
        &[constant_block(1); 6],
        LumaDctType::Frame,
    )
    .expect("bidirectional field plans fit");

    assert_eq!(frame[0], 13);
    assert_eq!(frame[layout.y_stride], 12);
    assert_eq!(frame[layout.cb_offset], 12);
}

#[test]
fn invalid_second_direction_field_plan_is_transactional() {
    let layout = layout();
    let forward = vec![10; layout.allocation_len()];
    let backward = vec![12; layout.allocation_len()];
    let valid = |reference| FieldPrediction {
        reference,
        top: FieldMotion {
            source: FieldParity::Top,
            vector: MotionVector::default(),
        },
        bottom: FieldMotion {
            source: FieldParity::Bottom,
            vector: MotionVector::default(),
        },
    };
    let invalid = FieldPrediction {
        reference: &backward,
        top: FieldMotion {
            source: FieldParity::Top,
            vector: MotionVector {
                horizontal: 0,
                vertical: -1,
            },
        },
        bottom: FieldMotion {
            source: FieldParity::Bottom,
            vector: MotionVector::default(),
        },
    };
    let mut frame = vec![0x5a; layout.allocation_len()];
    let original = frame.clone();

    assert!(matches!(
        reconstruct_field_predicted_frame_macroblock(
            layout,
            &mut frame,
            FieldBasedFramePrediction::Bidirectional {
                forward: valid(&forward),
                backward: invalid,
            },
            0,
            &zero_residuals(),
            LumaDctType::Frame,
        ),
        Err(FramePredictionReconstructionError {
            direction: Some(MotionDirection::Backward),
            error: InterMacroblockReconstructionError::PredictionOutOfBounds {
                plane: 0,
                source_x: 0,
                source_y: -1,
            },
        })
    ));
    assert_eq!(frame, original);
}

#[test]
fn selected_kernel_receives_both_fields_and_residuals() {
    use reconstruction::{
        MotionCompensationKernel, PredictionBlock, ResidualBlocks, ScalarMotionCompensation,
        reconstruct_field_predicted_frame_macroblock_with_kernel,
    };
    #[derive(Default)]
    struct CheckedKernel {
        predicted: usize,
        averaged: usize,
        residuals: usize,
    }
    impl MotionCompensationKernel for CheckedKernel {
        fn predict(&mut self, dst: &mut [u8], src: &[u8], block: PredictionBlock) {
            assert!(matches!((block.width, block.height), (16, 8) | (8, 4)));
            self.predicted += 1;
            ScalarMotionCompensation.predict(dst, src, block);
        }
        fn average(
            &mut self,
            dst: &mut [u8],
            a: &[u8],
            ap: PredictionBlock,
            b: &[u8],
            bp: PredictionBlock,
        ) {
            assert!(matches!((ap.width, ap.height), (16, 8) | (8, 4)));
            self.averaged += 1;
            ScalarMotionCompensation.average(dst, a, ap, b, bp);
        }
        fn add_residual_block(
            &mut self,
            dst: &mut [u8],
            origin: usize,
            stride: usize,
            block: &SpatialBlock,
        ) {
            self.residuals += 1;
            ScalarMotionCompensation.add_residual_block(dst, origin, stride, block);
        }
    }
    let layout = layout();
    let mut reference = vec![0; layout.allocation_len()];
    fill_field_gradient(&mut reference, layout, 20, 100);
    let direction = FieldPrediction {
        reference: &reference,
        top: FieldMotion {
            source: FieldParity::Bottom,
            vector: MotionVector {
                horizontal: 1,
                vertical: 1,
            },
        },
        bottom: FieldMotion {
            source: FieldParity::Top,
            vector: MotionVector::default(),
        },
    };
    let residuals = [constant_block(1); 6];
    for prediction in [
        FieldBasedFramePrediction::Forward(direction),
        FieldBasedFramePrediction::Backward(direction),
        FieldBasedFramePrediction::Bidirectional {
            forward: direction,
            backward: direction,
        },
        FieldBasedFramePrediction::DualPrime {
            same: direction,
            opposite: direction,
        },
    ] {
        for dct in [LumaDctType::Frame, LumaDctType::Field] {
            let mut expected = vec![0xa5; layout.allocation_len()];
            let mut actual = expected.clone();
            reconstruct_field_predicted_frame_macroblock(
                layout,
                &mut expected,
                prediction,
                0,
                &residuals,
                dct,
            )
            .unwrap();
            let mut kernel = CheckedKernel::default();
            reconstruct_field_predicted_frame_macroblock_with_kernel(
                layout,
                &mut actual,
                prediction,
                0,
                ResidualBlocks::Dense {
                    blocks: &residuals,
                    coded_block_pattern: None,
                },
                dct,
                &mut kernel,
            )
            .unwrap();
            assert_eq!(actual, expected);
            assert_eq!(kernel.predicted + kernel.averaged, 6);
            assert_eq!(kernel.residuals, 6);
        }
    }
}
