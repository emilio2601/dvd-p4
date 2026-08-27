use dvd_p4_mpeg2::{
    AspectRatio, DecodeLimits, FrameLayout, FrameRate, IntraMacroblockReconstructionError,
    SequenceParameters, SpatialBlock, StreamPosition, reconstruct_intra_macroblock,
};

fn layout(width: u16, height: u16) -> FrameLayout {
    let sequence = SequenceParameters {
        position: StreamPosition::byte(200),
        width,
        height,
        bit_rate_value: 1,
        vbv_buffer_size_value: 1,
        intra_quantizer_matrix: dvd_p4_mpeg2::IntraQuantizerMatrix::DEFAULT,
        non_intra_quantizer_matrix: dvd_p4_mpeg2::NonIntraQuantizerMatrix::DEFAULT,
        aspect_ratio: AspectRatio::Ratio4By3,
        progressive_sequence: true,
        frame_rate: FrameRate::Fps25,
        frame_rate_extension_n: 0,
        frame_rate_extension_d: 0,
        low_delay: false,
    };
    FrameLayout::for_sequence(sequence, DecodeLimits::default())
        .expect("fixture dimensions are within the default limits")
}

fn constant_block(sample: i16) -> SpatialBlock {
    SpatialBlock {
        samples: [sample; 64],
    }
}

#[test]
fn places_dense_luma_and_chroma_blocks_in_normative_order() {
    let layout = layout(16, 16);
    let mut frame = vec![0xee; 384];
    let blocks = [
        constant_block(10),
        constant_block(20),
        constant_block(30),
        constant_block(40),
        constant_block(50),
        constant_block(60),
    ];

    reconstruct_intra_macroblock(layout, &mut frame, 0, &blocks)
        .expect("the only macroblock fits the frame");

    let expected_top_luma_row = [
        10, 10, 10, 10, 10, 10, 10, 10, 20, 20, 20, 20, 20, 20, 20, 20,
    ];
    let expected_bottom_luma_row = [
        30, 30, 30, 30, 30, 30, 30, 30, 40, 40, 40, 40, 40, 40, 40, 40,
    ];
    for row in frame[..128].as_chunks::<16>().0 {
        assert_eq!(row, &expected_top_luma_row);
    }
    for row in frame[128..256].as_chunks::<16>().0 {
        assert_eq!(row, &expected_bottom_luma_row);
    }
    assert_eq!(&frame[256..320], &[50; 64]);
    assert_eq!(&frame[320..384], &[60; 64]);
}

#[test]
fn uses_zero_intra_prediction_and_saturates_decoded_samples() {
    let layout = layout(16, 16);
    let mut frame = vec![0x7b; 384];
    let mut first = constant_block(33);
    first.samples[..8].copy_from_slice(&[-256, -1, 0, 1, 127, 128, 254, 255]);
    let blocks = [
        first,
        constant_block(-1),
        constant_block(0),
        constant_block(255),
        constant_block(-256),
        constant_block(255),
    ];

    reconstruct_intra_macroblock(layout, &mut frame, 0, &blocks)
        .expect("the only macroblock fits the frame");

    assert_eq!(&frame[..8], &[0, 0, 0, 1, 127, 128, 254, 255]);
    assert_eq!(&frame[8..16], &[0; 8]);
    assert_eq!(&frame[128..136], &[0; 8]);
    assert_eq!(&frame[136..144], &[255; 8]);
    assert_eq!(&frame[256..320], &[0; 64]);
    assert_eq!(&frame[320..384], &[255; 64]);
}

#[test]
fn places_the_bottom_right_macroblock_in_coded_padding() {
    let layout = layout(17, 17);
    let mut frame = vec![0xa5; 1_536];
    let patterned = SpatialBlock {
        samples: std::array::from_fn(|index| i16::try_from(index).expect("index fits i16")),
    };
    let blocks = [
        patterned,
        constant_block(71),
        constant_block(72),
        constant_block(73),
        constant_block(81),
        constant_block(91),
    ];

    reconstruct_intra_macroblock(layout, &mut frame, 3, &blocks)
        .expect("address three is the bottom-right coded macroblock");

    // Independently calculated for coded Y stride 32, chroma stride 16,
    // Cb offset 1024, Cr offset 1280, macroblock row/column (1, 1).
    assert_eq!(&frame[528..536], &[0, 1, 2, 3, 4, 5, 6, 7]);
    assert_eq!(&frame[752..760], &[56, 57, 58, 59, 60, 61, 62, 63]);
    assert_eq!(&frame[536..544], &[71; 8]);
    assert_eq!(&frame[784..792], &[72; 8]);
    assert_eq!(&frame[792..800], &[73; 8]);
    assert_eq!(&frame[1_160..1_168], &[81; 8]);
    assert_eq!(&frame[1_416..1_424], &[91; 8]);

    assert_eq!(frame[0], 0xa5);
    assert_eq!(frame[527], 0xa5);
    assert_eq!(frame[1_159], 0xa5);
    assert_eq!(frame[1_415], 0xa5);
}

#[test]
fn rejects_a_short_frame_without_mutating_it() {
    let layout = layout(17, 17);
    let blocks = [constant_block(1); 6];
    let mut frame = vec![0x4c; 1_535];
    let original = frame.clone();

    assert_eq!(
        reconstruct_intra_macroblock(layout, &mut frame, 0, &blocks),
        Err(IntraMacroblockReconstructionError::FrameTooShort {
            required: 1_536,
            actual: 1_535,
        })
    );
    assert_eq!(frame, original);
}

#[test]
fn rejects_an_out_of_range_address_without_mutating_the_frame() {
    let layout = layout(17, 17);
    let blocks = [constant_block(1); 6];
    let mut frame = vec![0x3d; 1_536];
    let original = frame.clone();

    assert_eq!(
        reconstruct_intra_macroblock(layout, &mut frame, 4, &blocks),
        Err(IntraMacroblockReconstructionError::AddressOutOfRange {
            address: 4,
            macroblock_count: 4,
        })
    );
    assert_eq!(frame, original);
}

#[test]
fn leaves_storage_after_the_declared_frame_untouched() {
    let layout = layout(16, 16);
    let blocks = [constant_block(7); 6];
    let mut frame = vec![0xcc; 400];

    reconstruct_intra_macroblock(layout, &mut frame, 0, &blocks)
        .expect("extra caller storage is permitted");

    assert_eq!(&frame[384..], &[0xcc; 16]);
}
