//! Independent progressive P-picture control fixtures.
//!
//! The fixture-local packer transcribes syntax from ITU-T H.262 (02/2000),
//! second edition, clauses 6.2.2.1, 6.2.2.3, 6.2.3 through 6.2.6,
//! 6.3.10 through 6.3.18, 7.2, 7.6.3, and Annex B Tables B.1, B.3,
//! B.10, and B.12 through B.14. It does not call production encoders or
//! production VLC tables.

mod support;

use core::convert::Infallible;

use dvd_p4_mpeg2::{
    DecodeLimits, DecodedFrame, FrameLayout, FrameStore, Mpeg2Decoder, PictureCodingType,
    VideoEvent,
};
use support::PullDecoderTestExt;

#[derive(Clone, Copy, Debug, Default)]
struct VecStore;

impl FrameStore for VecStore {
    type WritableFrame = Vec<u8>;
    type SharedFrame = Vec<u8>;
    type Error = Infallible;

    fn try_allocate(
        &mut self,
        layout: FrameLayout,
    ) -> Result<dvd_p4_mpeg2::FrameAllocation<Self::WritableFrame>, Self::Error> {
        Ok(dvd_p4_mpeg2::FrameAllocation::Ready(vec![
            0xee;
            layout
                .allocation_len(
                )
        ]))
    }

    fn freeze(&mut self, frame: Self::WritableFrame) -> Self::SharedFrame {
        frame
    }
}

#[derive(Clone, Debug)]
struct OwnedPicture {
    coding_type: PictureCodingType,
    layout: FrameLayout,
    frame: Vec<u8>,
}

impl OwnedPicture {
    fn from_decoded(picture: DecodedFrame<Vec<u8>>) -> Self {
        Self {
            coding_type: picture.syntax.first_picture().header.coding_type,
            layout: picture.layout,
            frame: picture.frame,
        }
    }
}

#[derive(Default)]
struct FixtureBits {
    bytes: Vec<u8>,
    bit_len: usize,
}

impl FixtureBits {
    fn push(&mut self, value: u32, width: u8) {
        for shift in (0..width).rev() {
            if self.bit_len.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if value & (1 << shift) != 0 {
                self.bytes[self.bit_len / 8] |= 1 << (7 - self.bit_len % 8);
            }
            self.bit_len += 1;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        while !self.bit_len.is_multiple_of(8) {
            self.push(0, 1);
        }
        self.bytes
    }
}

fn append_start_code(bytes: &mut Vec<u8>, code: u8, payload: &[u8]) {
    bytes.extend_from_slice(&[0, 0, 1, code]);
    bytes.extend_from_slice(payload);
}

fn append_sequence(bytes: &mut Vec<u8>, width: u16, height: u16) {
    let mut header = FixtureBits::default();
    header.push(u32::from(width), 12);
    header.push(u32::from(height), 12);
    header.push(2, 4); // 4:3 display_aspect_ratio
    header.push(3, 4); // 25 Hz frame_rate_code
    header.push(1, 18); // bounded non-zero bit_rate_value
    header.push(1, 1); // marker_bit
    header.push(1, 10); // bounded non-zero vbv_buffer_size_value
    header.push(0, 1); // constrained_parameters_flag
    header.push(0, 1); // load_intra_quantiser_matrix
    header.push(0, 1); // load_non_intra_quantiser_matrix
    append_start_code(bytes, 0xb3, &header.finish());

    let mut extension = FixtureBits::default();
    extension.push(1, 4); // sequence_extension_id
    extension.push(0x48, 8); // Main Profile at Main Level
    extension.push(1, 1); // progressive_sequence
    extension.push(1, 2); // 4:2:0 chroma_format
    extension.push(0, 2); // horizontal_size_extension
    extension.push(0, 2); // vertical_size_extension
    extension.push(0, 12); // bit_rate_extension
    extension.push(1, 1); // marker_bit
    extension.push(0, 8); // vbv_buffer_size_extension
    extension.push(0, 1); // low_delay
    extension.push(0, 2); // frame_rate_extension_n
    extension.push(0, 5); // frame_rate_extension_d
    append_start_code(bytes, 0xb5, &extension.finish());
}

fn append_picture_header(bytes: &mut Vec<u8>, temporal_reference: u16, coding_type: u8) {
    let mut picture = FixtureBits::default();
    picture.push(u32::from(temporal_reference), 10);
    picture.push(u32::from(coding_type), 3);
    picture.push(0xffff, 16); // vbv_delay
    if coding_type == 2 {
        picture.push(0, 1); // full_pel_forward_vector
        picture.push(7, 3); // MPEG-1 compatibility forward_f_code
    }
    picture.push(0, 1); // extra_bit_picture
    append_start_code(bytes, 0x00, &picture.finish());
}

fn append_picture_coding_extension(bytes: &mut Vec<u8>, forward_f_code: u8) {
    let mut extension = FixtureBits::default();
    extension.push(8, 4); // picture_coding_extension_id
    extension.push(u32::from(forward_f_code), 4); // forward horizontal f_code
    extension.push(u32::from(forward_f_code), 4); // forward vertical f_code
    extension.push(15, 4); // unused backward horizontal f_code
    extension.push(15, 4); // unused backward vertical f_code
    extension.push(0, 2); // eight-bit intra_dc_precision
    extension.push(3, 2); // frame picture_structure
    extension.push(0, 1); // top_field_first
    extension.push(1, 1); // frame_pred_frame_dct
    extension.push(0, 1); // concealment_motion_vectors
    extension.push(0, 1); // linear q_scale_type
    extension.push(0, 1); // default intra_vlc_format
    extension.push(0, 1); // normal alternate_scan
    extension.push(0, 1); // repeat_first_field
    extension.push(1, 1); // chroma_420_type
    extension.push(1, 1); // progressive_frame
    extension.push(0, 1); // composite_display_flag
    append_start_code(bytes, 0xb5, &extension.finish());
}

fn append_quant_matrix_extension(bytes: &mut Vec<u8>, non_intra_weight: u8) {
    let mut extension = FixtureBits::default();
    extension.push(3, 4); // quant_matrix_extension_id
    extension.push(0, 1); // load_intra_quantiser_matrix
    extension.push(1, 1); // load_non_intra_quantiser_matrix
    for _ in 0..64 {
        extension.push(u32::from(non_intra_weight), 8);
    }
    extension.push(0, 1); // load_chroma_intra_quantiser_matrix
    extension.push(0, 1); // load_chroma_non_intra_quantiser_matrix
    append_start_code(bytes, 0xb5, &extension.finish());
}

// Literal H.262 Annex B Tables B.12 and B.13 entries indexed by dct_dc_size.
const LUMA_DC_CODES: [(u32, u8); 9] = [
    (0b100, 3),
    (0b00, 2),
    (0b01, 2),
    (0b101, 3),
    (0b110, 3),
    (0b1110, 4),
    (0b1_1110, 5),
    (0b11_1110, 6),
    (0b111_1110, 7),
];
const CHROMA_DC_CODES: [(u32, u8); 9] = [
    (0b00, 2),
    (0b01, 2),
    (0b10, 2),
    (0b110, 3),
    (0b1110, 4),
    (0b1_1110, 5),
    (0b11_1110, 6),
    (0b111_1110, 7),
    (0b1111_1110, 8),
];

fn differential_size(differential: i16) -> u8 {
    if differential == 0 {
        0
    } else {
        u8::try_from(16 - differential.unsigned_abs().leading_zeros())
            .expect("an i16 differential size fits u8")
    }
}

fn push_intra_block(bits: &mut FixtureBits, luma: bool, differential: i16) {
    let size = differential_size(differential);
    let (code, width) = if luma {
        LUMA_DC_CODES[usize::from(size)]
    } else {
        CHROMA_DC_CODES[usize::from(size)]
    };
    bits.push(code, width);
    if size != 0 {
        let raw = if differential > 0 {
            u32::try_from(differential).expect("positive DC differential fits u32")
        } else {
            u32::try_from(i32::from(differential) + (1_i32 << size) - 1)
                .expect("negative DC differential maps to a non-negative bit pattern")
        };
        bits.push(raw, size);
    }
    bits.push(0b10, 2); // Table B.14 end_of_block
}

fn push_intra_macroblock(
    bits: &mut FixtureBits,
    mode_code: (u32, u8),
    luma: [u8; 4],
    cb: u8,
    cr: u8,
    predictors: &mut [i16; 3],
) {
    bits.push(mode_code.0, mode_code.1);
    for value in luma {
        let differential = i16::from(value) - predictors[0];
        push_intra_block(bits, true, differential);
        predictors[0] = i16::from(value);
    }
    for (index, value) in [(1, cb), (2, cr)] {
        let differential = i16::from(value) - predictors[index];
        push_intra_block(bits, false, differential);
        predictors[index] = i16::from(value);
    }
}

fn append_i_picture<const WIDTH: usize>(bytes: &mut Vec<u8>, rows: &[[([u8; 4], u8, u8); WIDTH]]) {
    append_picture_header(bytes, 0, 1);
    append_picture_coding_extension(bytes, 15);
    for (row_index, row) in rows.iter().enumerate() {
        let mut slice = FixtureBits::default();
        slice.push(8, 5); // quantiser_scale_code
        slice.push(0, 1); // extra_bit_slice
        let mut predictors = [128_i16; 3];
        for &(luma, cb, cr) in row {
            slice.push(1, 1); // Table B.1 macroblock_address_increment one
            push_intra_macroblock(&mut slice, (0b1, 1), luma, cb, cr, &mut predictors);
        }
        append_start_code(
            bytes,
            u8::try_from(row_index + 1).expect("fixture slice row fits a start-code byte"),
            &slice.finish(),
        );
    }
}

fn decode(bytes: &[u8]) -> Vec<OwnedPicture> {
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecStore);
    let mut pictures = Vec::new();
    let mut collect = |event| {
        if let VideoEvent::Frame(picture) = event {
            pictures.push(OwnedPicture::from_decoded(picture));
        }
    };
    decoder
        .push(bytes, &mut collect)
        .expect("independently packed control stream is valid");
    decoder
        .finish(&mut collect)
        .expect("control stream is complete");
    pictures
}

fn plane_row(frame: &[u8], stride: usize, row: usize) -> &[u8] {
    &frame[row * stride..(row + 1) * stride]
}

fn split_macroblock_row(left: u8, right: u8) -> [u8; 16] {
    let mut row = [left; 16];
    row[8..].fill(right);
    row
}

fn shifted_macroblock_row(left: u8, right: u8, tail: u8) -> [u8; 16] {
    let mut row = [left; 16];
    row[7..15].fill(right);
    row[15] = tail;
    row
}

fn matrix_persistence_stream(load_custom_matrix: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    append_sequence(&mut bytes, 16, 16);
    append_i_picture(&mut bytes, &[[([128; 4], 128, 128)]]);

    for temporal_reference in 1..=2 {
        append_picture_header(&mut bytes, temporal_reference, 2);
        append_picture_coding_extension(&mut bytes, 1);
        if load_custom_matrix && temporal_reference == 1 {
            append_quant_matrix_extension(&mut bytes, 32);
        }
        let mut slice = FixtureBits::default();
        slice.push(8, 5);
        slice.push(0, 1);
        slice.push(1, 1); // address zero
        slice.push(0b01, 2); // Table B.3 pattern with implicit zero motion
        slice.push(0b1010, 4); // Table B.9 coded_block_pattern 32: luma block zero
        slice.push(0b10, 2); // dct_coeff_first run zero, level +1
        slice.push(0b10, 2); // dct_coeff_next end_of_block
        append_start_code(&mut bytes, 0x01, &slice.finish());
    }
    append_start_code(&mut bytes, 0xb7, &[]);
    bytes
}

#[test]
fn reconstructs_residual_motion_boundary_skip_and_intra_transitions() {
    let mut bytes = Vec::new();
    append_sequence(&mut bytes, 80, 16);

    let reference_row = [([40, 60, 80, 100], 110, 120), ([120; 4], 110, 120)];
    append_picture_header(&mut bytes, 0, 1);
    append_picture_coding_extension(&mut bytes, 15);
    let mut i_slice = FixtureBits::default();
    i_slice.push(8, 5);
    i_slice.push(0, 1);
    let mut predictors = [128_i16; 3];
    for &(luma, cb, cr) in &reference_row {
        i_slice.push(1, 1);
        push_intra_macroblock(&mut i_slice, (0b1, 1), luma, cb, cr, &mut predictors);
    }
    for value in [130, 140, 150] {
        i_slice.push(1, 1);
        push_intra_macroblock(
            &mut i_slice,
            (0b1, 1),
            [value; 4],
            110,
            120,
            &mut predictors,
        );
    }
    append_start_code(&mut bytes, 0x01, &i_slice.finish());

    append_picture_header(&mut bytes, 1, 2);
    append_picture_coding_extension(&mut bytes, 4);
    let mut p_slice = FixtureBits::default();
    p_slice.push(8, 5);
    p_slice.push(0, 1);

    p_slice.push(1, 1); // address 0
    p_slice.push(0b001, 3); // Table B.3 forward motion, no pattern
    // Table B.10 magnitude one, positive sign, residual one at f_code=4:
    // ((1 - 1) * 8) + 1 + 1 = +2 half-luma samples (one integer pixel).
    p_slice.push(0b01, 2);
    p_slice.push(0, 1);
    p_slice.push(1, 3);
    p_slice.push(1, 1); // zero vertical motion_code

    p_slice.push(0b011, 3); // increment two: address 1 is skipped, target is 2
    p_slice.push(0b001, 3); // explicit forward motion, no pattern
    // The skipped macroblock resets PMV, so encoding +2 again selects source
    // columns 33 through 48. Carrying address 0's PMV would instead yield +4.
    p_slice.push(0b01, 2);
    p_slice.push(0, 1);
    p_slice.push(1, 3);
    p_slice.push(1, 1); // zero vertical motion_code

    p_slice.push(1, 1); // address 3
    // The preceding inter/skip chain resets DC predictors, so +72 reconstructs
    // 200 rather than carrying state from another intra macroblock.
    let mut p_predictors = [128_i16; 3];
    push_intra_macroblock(
        &mut p_slice,
        (0b00011, 5),
        [200; 4],
        90,
        170,
        &mut p_predictors,
    );

    p_slice.push(1, 1); // address 4
    p_slice.push(0b001, 3); // explicit forward motion, no pattern
    // Table B.10 magnitude 16, negative sign, residual seven at f_code=4:
    // -(((16 - 1) * 8) + 7 + 1) = -128. The preceding intra macroblock must
    // reset address 2's +2 PMV for address 4 to select the exact left boundary.
    p_slice.push(0b00_0000_1100, 10);
    p_slice.push(1, 1);
    p_slice.push(7, 3);
    p_slice.push(1, 1); // zero vertical motion_code
    append_start_code(&mut bytes, 0x01, &p_slice.finish());
    append_start_code(&mut bytes, 0xb7, &[]);

    let pictures = decode(&bytes);
    assert_eq!(pictures.len(), 2);
    assert_eq!(pictures[1].coding_type, PictureCodingType::P);
    assert_eq!(
        (
            pictures[1].layout.visible_width,
            pictures[1].layout.visible_height
        ),
        (80, 16)
    );
    let reference = &pictures[0].frame;
    let predicted = &pictures[1].frame;

    for row in 0..16 {
        let reference_row = plane_row(reference, 80, row);
        let expected_boundary = if row < 8 {
            split_macroblock_row(40, 60)
        } else {
            split_macroblock_row(80, 100)
        };
        assert_eq!(&reference_row[..16], &expected_boundary);
        let row_pixels = plane_row(predicted, 80, row);
        let shifted_boundary = if row < 8 {
            shifted_macroblock_row(40, 60, 120)
        } else {
            shifted_macroblock_row(80, 100, 120)
        };
        assert_eq!(&row_pixels[..16], &shifted_boundary);
        assert_eq!(&row_pixels[16..32], &[120; 16]);
        assert_eq!(&row_pixels[32..47], &[130; 15]);
        assert_eq!(row_pixels[47], 140);
        assert_eq!(&row_pixels[48..64], &[200; 16]);
        assert_eq!(&row_pixels[64..], &expected_boundary);
    }
}

#[test]
fn resets_dc_and_pmv_at_each_slice_boundary() {
    let mut bytes = Vec::new();
    append_sequence(&mut bytes, 32, 48);
    let reference_rows = [
        [([128; 4], 128, 128), ([128; 4], 128, 128)],
        [([120; 4], 128, 128), ([130; 4], 128, 128)],
        [([40, 60, 80, 100], 128, 128), ([120; 4], 128, 128)],
    ];
    append_i_picture(&mut bytes, &reference_rows);

    append_picture_header(&mut bytes, 1, 2);
    append_picture_coding_extension(&mut bytes, 4);

    let mut first = FixtureBits::default();
    first.push(8, 5);
    first.push(0, 1);
    let mut predictors = [128_i16; 3];
    for _ in 0..2 {
        first.push(1, 1);
        push_intra_macroblock(
            &mut first,
            (0b00011, 5),
            [160; 4],
            128,
            128,
            &mut predictors,
        );
    }
    append_start_code(&mut bytes, 0x01, &first.finish());

    let mut second = FixtureBits::default();
    second.push(8, 5);
    second.push(0, 1);
    second.push(1, 1);
    // Slice entry resets DC from 160 to 128, making +52 reconstruct 180.
    predictors = [128; 3];
    push_intra_macroblock(
        &mut second,
        (0b00011, 5),
        [180; 4],
        128,
        128,
        &mut predictors,
    );
    second.push(1, 1);
    second.push(0b001, 3);
    second.push(0b01, 2); // magnitude one
    second.push(1, 1); // negative
    second.push(1, 3); // residual one -> -2
    second.push(1, 1); // vertical zero
    append_start_code(&mut bytes, 0x02, &second.finish());

    let mut third = FixtureBits::default();
    third.push(8, 5);
    third.push(0, 1);
    for _ in 0..2 {
        third.push(1, 1);
        third.push(0b001, 3);
        third.push(1, 1); // zero horizontal differential and, after reset, PMV
        third.push(1, 1); // zero vertical differential
    }
    append_start_code(&mut bytes, 0x03, &third.finish());
    append_start_code(&mut bytes, 0xb7, &[]);

    let pictures = decode(&bytes);
    assert_eq!(pictures.len(), 2);
    let predicted = &pictures[1].frame;
    for row in 0..16 {
        assert_eq!(plane_row(predicted, 32, row), &[160; 32]);
    }
    for row in 16..32 {
        assert_eq!(&plane_row(predicted, 32, row)[..16], &[180; 16]);
    }
    for row in 32..48 {
        let expected = if row < 40 {
            split_macroblock_row(40, 60)
        } else {
            split_macroblock_row(80, 100)
        };
        assert_eq!(&plane_row(predicted, 32, row)[..16], &expected);
    }
}

#[test]
fn persists_a_picture_level_non_intra_matrix_into_the_next_p_picture() {
    let pictures = decode(&matrix_persistence_stream(true));
    let default_matrix_pictures = decode(&matrix_persistence_stream(false));
    assert_eq!(pictures.len(), 3);
    assert_eq!(default_matrix_pictures.len(), 3);
    assert_ne!(
        pictures[1].frame, default_matrix_pictures[1].frame,
        "weight 32 must reconstruct differently from the default weight 16"
    );
    assert!(
        pictures[1].frame[..64]
            .iter()
            .zip(&pictures[0].frame[..64])
            .any(|(predicted, reference)| predicted != reference)
    );
    for ((base, first), second) in pictures[0]
        .frame
        .iter()
        .zip(&pictures[1].frame)
        .zip(&pictures[2].frame)
    {
        assert_eq!(
            i16::from(*second) - i16::from(*first),
            i16::from(*first) - i16::from(*base),
            "the second P picture must reuse the first picture's matrix update"
        );
    }
}
