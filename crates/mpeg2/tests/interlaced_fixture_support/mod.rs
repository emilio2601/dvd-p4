//! Independent MPEG-2 fixture packing for interlaced frame-picture tests.
//!
//! This module deliberately contains its own bit accumulator and literal
//! syntax values. It does not call production parsers, encoders, VLC tables,
//! or reconstruction helpers while constructing a stream.

#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Debug)]
pub struct FramePictureFixture {
    pub progressive_sequence: bool,
    pub progressive_frame: bool,
    pub frame_pred_frame_dct: bool,
    pub top_field_first: bool,
    pub dct_type: Option<bool>,
}

impl FramePictureFixture {
    pub const PROGRESSIVE_CONTROL: Self = Self {
        progressive_sequence: true,
        progressive_frame: true,
        frame_pred_frame_dct: true,
        top_field_first: false,
        dct_type: None,
    };

    pub const INTERLACED_FRAME_DCT: Self = Self {
        progressive_sequence: false,
        progressive_frame: false,
        frame_pred_frame_dct: true,
        top_field_first: true,
        dct_type: None,
    };

    pub const INTERLACED_EXPLICIT_FRAME_DCT: Self = Self {
        progressive_sequence: false,
        progressive_frame: false,
        frame_pred_frame_dct: false,
        top_field_first: true,
        dct_type: Some(false),
    };

    pub const INTERLACED_FIELD_DCT: Self = Self {
        progressive_sequence: false,
        progressive_frame: false,
        frame_pred_frame_dct: false,
        top_field_first: true,
        dct_type: Some(true),
    };
}

#[derive(Clone, Copy, Debug)]
pub enum RejectedPictureControl {
    TopFieldPicture,
    Chroma420Mismatch,
    RepeatFirstField,
}

#[derive(Default)]
struct LiteralBits {
    bytes: Vec<u8>,
    bit_len: usize,
}

impl LiteralBits {
    fn push(&mut self, value: u32, width: u8) {
        assert!(width <= 32);
        if width < 32 {
            assert!(value < (1_u32 << width));
        }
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

/// Packs a complete 16x32 Main Profile/Main Level I-frame elementary stream.
///
/// All six blocks contain a zero DC differential followed by end-of-block, so
/// the independently expected visible Y, Cb, and Cr samples are all 128. When
/// `frame_pred_frame_dct` is false, `dct_type` is inserted at the macroblock
/// syntax position and can select frame or field DCT without changing this
/// DC-only expected image.
pub fn neutral_i_frame_stream(config: FramePictureFixture) -> Vec<u8> {
    assert_eq!(
        config.dct_type.is_some(),
        !config.frame_pred_frame_dct,
        "dct_type is present exactly when frame_pred_frame_dct is zero"
    );

    let mut stream = Vec::new();
    append_unit(&mut stream, 0xb3, &sequence_header());
    append_unit(
        &mut stream,
        0xb5,
        &sequence_extension(config.progressive_sequence),
    );
    append_unit(&mut stream, 0x00, &i_picture_header());
    append_unit(&mut stream, 0xb5, &picture_coding_extension(config));
    append_unit(&mut stream, 0x01, &neutral_i_slice(config));
    append_unit(&mut stream, 0x02, &neutral_i_slice(config));
    append_unit(&mut stream, 0xb7, &[]);
    stream
}

/// Packs a 16x32 I-frame whose four luma blocks in each macroblock decode to
/// constant values 100, 110, 120, and 130 in transmitted block order.
///
/// With frame DCT those values occupy the four spatial 8x8 quadrants. With
/// field DCT the first pair occupies even lines and the second pair odd lines.
/// This gives the tests an exact placement oracle without using an IDCT or any
/// production reconstruction logic to construct expected samples.
pub fn patterned_i_frame_stream(config: FramePictureFixture) -> Vec<u8> {
    assert!(!config.frame_pred_frame_dct);
    assert!(config.dct_type.is_some());

    let mut stream = Vec::new();
    append_unit(&mut stream, 0xb3, &sequence_header());
    append_unit(
        &mut stream,
        0xb5,
        &sequence_extension(config.progressive_sequence),
    );
    append_unit(&mut stream, 0x00, &i_picture_header());
    append_unit(&mut stream, 0xb5, &picture_coding_extension(config));
    append_unit(&mut stream, 0x01, &patterned_i_slice(config));
    append_unit(&mut stream, 0x02, &patterned_i_slice(config));
    append_unit(&mut stream, 0xb7, &[]);
    stream
}

/// Packs an interlaced I0/P1 stream whose P macroblocks use field prediction.
///
/// `field_select[0]` selects the reference field for the first 16x8 prediction
/// and `field_select[1]` selects it for the second. Both vectors are zero and
/// the independently packed I anchor is neutral, so every output sample must
/// remain 128 for all four selection combinations.
pub fn neutral_i_p_field_prediction_stream(field_select: [bool; 2]) -> Vec<u8> {
    let config = FramePictureFixture::INTERLACED_EXPLICIT_FRAME_DCT;
    let mut stream = Vec::new();
    append_unit(&mut stream, 0xb3, &sequence_header());
    append_unit(&mut stream, 0xb5, &sequence_extension(false));
    append_unit(&mut stream, 0x00, &i_picture_header());
    append_unit(&mut stream, 0xb5, &picture_coding_extension(config));
    append_unit(&mut stream, 0x01, &neutral_i_slice(config));
    append_unit(&mut stream, 0x02, &neutral_i_slice(config));

    append_unit(&mut stream, 0x00, &p_picture_header(1));
    append_unit(&mut stream, 0xb5, &p_picture_coding_extension());
    append_unit(&mut stream, 0x01, &neutral_p_field_slice(field_select));
    append_unit(&mut stream, 0x02, &neutral_p_field_slice(field_select));
    append_unit(&mut stream, 0xb7, &[]);
    stream
}

/// Packs an otherwise valid interlaced I0/P1 stream whose two-field pictures
/// would output `top,bottom,bottom,top` in presentation order.
pub fn mismatched_output_field_parity_stream() -> (Vec<u8>, (u64, u8)) {
    let config = FramePictureFixture::INTERLACED_EXPLICIT_FRAME_DCT;
    let mut stream = Vec::new();
    append_unit(&mut stream, 0xb3, &sequence_header());
    append_unit(&mut stream, 0xb5, &sequence_extension(false));
    append_unit(&mut stream, 0x00, &i_picture_header());
    append_unit(&mut stream, 0xb5, &picture_coding_extension(config));
    append_unit(&mut stream, 0x01, &neutral_i_slice(config));
    append_unit(&mut stream, 0x02, &neutral_i_slice(config));

    append_unit(&mut stream, 0x00, &p_picture_header(1));
    let coding_payload_offset = u64::try_from(stream.len() + 4).expect("fixture length fits u64");
    append_unit(
        &mut stream,
        0xb5,
        &p_picture_coding_extension_with_top_field_first(false),
    );
    append_unit(&mut stream, 0x01, &neutral_p_field_slice([false, true]));
    append_unit(&mut stream, 0x02, &neutral_p_field_slice([false, true]));
    append_unit(&mut stream, 0xb7, &[]);
    (stream, (coding_payload_offset + 3, 0))
}

/// Packs an interlaced I0/P1 stream whose P macroblocks explicitly select
/// frame prediction because `frame_pred_frame_dct` is zero.
pub fn neutral_i_p_frame_prediction_stream() -> Vec<u8> {
    let config = FramePictureFixture::INTERLACED_EXPLICIT_FRAME_DCT;
    let mut stream = Vec::new();
    append_unit(&mut stream, 0xb3, &sequence_header());
    append_unit(&mut stream, 0xb5, &sequence_extension(false));
    append_unit(&mut stream, 0x00, &i_picture_header());
    append_unit(&mut stream, 0xb5, &picture_coding_extension(config));
    append_unit(&mut stream, 0x01, &neutral_i_slice(config));
    append_unit(&mut stream, 0x02, &neutral_i_slice(config));
    append_unit(&mut stream, 0x00, &p_picture_header(1));
    append_unit(&mut stream, 0xb5, &p_picture_coding_extension());
    append_unit(&mut stream, 0x01, &neutral_p_frame_slice());
    append_unit(&mut stream, 0x02, &neutral_p_frame_slice());
    append_unit(&mut stream, 0xb7, &[]);
    stream
}

/// Packs an interlaced I0/P1 stream whose P macroblocks use frame-picture
/// dual-prime. The coded vector and horizontal `dmvector` are zero; vertical
/// `dmvector` is +1 so both derived vectors remain inside the 16x32 anchor.
pub fn neutral_i_p_frame_dual_prime_stream(top_field_first: bool) -> Vec<u8> {
    let config = FramePictureFixture {
        top_field_first,
        ..FramePictureFixture::INTERLACED_EXPLICIT_FRAME_DCT
    };
    let mut stream = Vec::new();
    append_unit(&mut stream, 0xb3, &sequence_header());
    append_unit(&mut stream, 0xb5, &sequence_extension(false));
    append_unit(&mut stream, 0x00, &i_picture_header());
    append_unit(&mut stream, 0xb5, &picture_coding_extension(config));
    append_unit(&mut stream, 0x01, &neutral_i_slice(config));
    append_unit(&mut stream, 0x02, &neutral_i_slice(config));
    append_unit(&mut stream, 0x00, &p_picture_header(1));
    append_unit(
        &mut stream,
        0xb5,
        &p_picture_coding_extension_with_top_field_first(top_field_first),
    );
    append_unit(&mut stream, 0x01, &neutral_p_dual_prime_slice(true));
    append_unit(&mut stream, 0x02, &neutral_p_dual_prime_slice(false));
    append_unit(&mut stream, 0xb7, &[]);
    stream
}

/// Appends a B picture after a frame-dual-prime P anchor. H.262 clause 7.6.1
/// forbids a B picture temporally between that anchor and its reference.
pub fn frame_dual_prime_followed_by_b_stream() -> (Vec<u8>, (u64, u8)) {
    let mut stream = neutral_i_p_frame_dual_prime_stream(true);
    stream.truncate(stream.len() - 4); // replace sequence_end_code
    let picture_prefix = stream.len();
    append_unit(&mut stream, 0x00, &b_picture_header(2));
    append_unit(&mut stream, 0xb5, &b_picture_coding_extension());
    append_unit(&mut stream, 0xb7, &[]);
    (
        stream,
        (
            u64::try_from(picture_prefix + 5).expect("fixture position fits u64"),
            2,
        ),
    )
}

/// Packs a field-DCT I0 anchor followed by a zero-vector, field-predicted P1.
/// The I anchor's top and bottom luma fields have distinct constant values, so
/// the selected-field bits materially determine every P luma output line.
pub fn patterned_i_p_field_prediction_stream(field_select: [bool; 2]) -> Vec<u8> {
    let config = FramePictureFixture::INTERLACED_FIELD_DCT;
    let mut stream = Vec::new();
    append_unit(&mut stream, 0xb3, &sequence_header());
    append_unit(&mut stream, 0xb5, &sequence_extension(false));
    append_unit(&mut stream, 0x00, &i_picture_header());
    append_unit(&mut stream, 0xb5, &picture_coding_extension(config));
    append_unit(&mut stream, 0x01, &patterned_i_slice(config));
    append_unit(&mut stream, 0x02, &patterned_i_slice(config));

    append_unit(&mut stream, 0x00, &p_picture_header(1));
    append_unit(&mut stream, 0xb5, &p_picture_coding_extension());
    append_unit(&mut stream, 0x01, &neutral_p_field_slice(field_select));
    append_unit(&mut stream, 0x02, &neutral_p_field_slice(field_select));
    append_unit(&mut stream, 0xb7, &[]);
    stream
}

/// Packs a 48x32 interlaced I0/P1 stream. Each P slice has explicit
/// field-predicted macroblocks at addresses zero and two; address increment
/// two creates a frame-predicted, zero-vector skipped macroblock at address
/// one. All source samples are neutral, providing an exact output oracle.
pub fn neutral_i_p_field_prediction_skip_stream() -> Vec<u8> {
    let config = FramePictureFixture::INTERLACED_EXPLICIT_FRAME_DCT;
    let mut stream = Vec::new();
    append_unit(&mut stream, 0xb3, &sequence_header_for(48, 32));
    append_unit(&mut stream, 0xb5, &sequence_extension(false));
    append_unit(&mut stream, 0x00, &i_picture_header());
    append_unit(&mut stream, 0xb5, &picture_coding_extension(config));
    for code in [0x01, 0x02] {
        append_unit(&mut stream, code, &neutral_i_slice_many(config, 3));
    }

    append_unit(&mut stream, 0x00, &p_picture_header(1));
    append_unit(&mut stream, 0xb5, &p_picture_coding_extension());
    for code in [0x01, 0x02] {
        append_unit(&mut stream, code, &neutral_p_field_skip_slice());
    }
    append_unit(&mut stream, 0xb7, &[]);
    stream
}

/// Packs 48x32 interlaced pictures in coded order I0 P3 B1. The I/P anchors
/// contain repeated, field-DCT luma bands. In each B slice, address zero uses
/// field prediction whose top primary PMV is +2 half-luma samples, address one
/// is skipped and therefore uses that primary PMV as a frame vector, and
/// address two explicitly cancels the top PMV. The skip is consequently
/// observable on both destination fields without a production oracle.
pub fn patterned_i_p_b_field_prediction_skip_stream() -> Vec<u8> {
    let config = FramePictureFixture::INTERLACED_FIELD_DCT;
    let mut stream = Vec::new();
    append_unit(&mut stream, 0xb3, &sequence_header_for(48, 32));
    append_unit(&mut stream, 0xb5, &sequence_extension(false));
    append_unit(&mut stream, 0x00, &i_picture_header());
    append_unit(&mut stream, 0xb5, &picture_coding_extension(config));
    for code in [0x01, 0x02] {
        append_unit(&mut stream, code, &patterned_i_slice_many(config, 3));
    }

    append_unit(&mut stream, 0x00, &p_picture_header(3));
    append_unit(&mut stream, 0xb5, &p_picture_coding_extension());
    for code in [0x01, 0x02] {
        append_unit(
            &mut stream,
            code,
            &neutral_p_field_slice_many([false, true], 3),
        );
    }

    append_unit(&mut stream, 0x00, &b_picture_header(1));
    append_unit(&mut stream, 0xb5, &b_picture_coding_extension());
    for code in [0x01, 0x02] {
        append_unit(&mut stream, code, &b_forward_field_skip_slice());
    }
    append_unit(&mut stream, 0xb7, &[]);
    stream
}

/// Packs a 32x32 field-DCT I0 anchor followed by an interlaced P1. The first
/// P macroblock is intra and carries a -2 half-luma concealment vector after
/// its explicit `dct_type`; the following frame-predicted macroblock encodes
/// zero motion differentials and must inherit that PMV. The inherited -1 pixel
/// displacement is observable at the patterned anchor's block boundary.
pub fn patterned_i_p_intra_concealment_stream() -> Vec<u8> {
    let config = FramePictureFixture::INTERLACED_FIELD_DCT;
    let mut stream = Vec::new();
    append_unit(&mut stream, 0xb3, &sequence_header_for(32, 32));
    append_unit(&mut stream, 0xb5, &sequence_extension(false));
    append_unit(&mut stream, 0x00, &i_picture_header());
    append_unit(&mut stream, 0xb5, &picture_coding_extension(config));
    for code in [0x01, 0x02] {
        append_unit(&mut stream, code, &patterned_i_slice_many(config, 2));
    }

    append_unit(&mut stream, 0x00, &p_picture_header(1));
    append_unit(
        &mut stream,
        0xb5,
        &p_picture_coding_extension_with_concealment(true),
    );
    for code in [0x01, 0x02] {
        append_unit(&mut stream, code, &p_intra_concealment_carry_slice());
    }
    append_unit(&mut stream, 0xb7, &[]);
    stream
}

/// Packs one interlaced-sequence I picture whose coding extension is rejected
/// at the selected control. The returned raw byte/bit pair is independently
/// counted from H.262 picture-coding-extension syntax.
pub fn rejected_picture_control_stream(control: RejectedPictureControl) -> (Vec<u8>, (u64, u8)) {
    let mut stream = Vec::new();
    append_unit(&mut stream, 0xb3, &sequence_header());
    append_unit(&mut stream, 0xb5, &sequence_extension(false));
    append_unit(&mut stream, 0x00, &i_picture_header());
    let payload_offset = u64::try_from(stream.len() + 4).expect("fixture length fits u64");
    append_unit(
        &mut stream,
        0xb5,
        &rejected_picture_coding_extension(control),
    );
    append_unit(&mut stream, 0xb7, &[]);
    let relative_bit = match control {
        RejectedPictureControl::TopFieldPicture => 22,
        RejectedPictureControl::RepeatFirstField => 30,
        RejectedPictureControl::Chroma420Mismatch => 31,
    };
    (
        stream,
        (
            payload_offset + relative_bit / 8,
            u8::try_from(relative_bit % 8).expect("bit offset fits u8"),
        ),
    )
}

/// Packs a complete neutral I anchor followed by a P field-prediction slice
/// that ends immediately after the second `motion_vertical_field_select` bit.
/// The returned byte offset is the independently counted position of the
/// missing second horizontal `motion_code`.
pub fn truncated_second_field_vector_stream() -> (Vec<u8>, u64) {
    let config = FramePictureFixture::INTERLACED_EXPLICIT_FRAME_DCT;
    let mut stream = Vec::new();
    append_unit(&mut stream, 0xb3, &sequence_header());
    append_unit(&mut stream, 0xb5, &sequence_extension(false));
    append_unit(&mut stream, 0x00, &i_picture_header());
    append_unit(&mut stream, 0xb5, &picture_coding_extension(config));
    append_unit(&mut stream, 0x01, &neutral_i_slice(config));
    append_unit(&mut stream, 0x02, &neutral_i_slice(config));
    append_unit(&mut stream, 0x00, &p_picture_header(1));
    append_unit(&mut stream, 0xb5, &p_picture_coding_extension());

    let payload_offset = u64::try_from(stream.len() + 4).expect("fixture length fits u64");
    append_unit(&mut stream, 0x01, &truncated_second_field_vector_slice());
    append_unit(&mut stream, 0xb7, &[]);
    (stream, payload_offset + 2)
}

/// Packs neutral interlaced frame pictures in coded order I0 P3 B1 B2. P3 and
/// B1 use field prediction; B2 is backward-only field prediction. The selected
/// fields differ deliberately, while zero vectors and neutral anchors make the
/// exact presentation-order output I0 B1 B2 P3 uniformly 128.
pub fn neutral_i_p_b_b_field_prediction_stream() -> Vec<u8> {
    let config = FramePictureFixture::INTERLACED_EXPLICIT_FRAME_DCT;
    let mut stream = Vec::new();
    append_unit(&mut stream, 0xb3, &sequence_header());
    append_unit(&mut stream, 0xb5, &sequence_extension(false));
    append_unit(&mut stream, 0x00, &i_picture_header());
    append_unit(&mut stream, 0xb5, &picture_coding_extension(config));
    append_unit(&mut stream, 0x01, &neutral_i_slice(config));
    append_unit(&mut stream, 0x02, &neutral_i_slice(config));

    append_unit(&mut stream, 0x00, &p_picture_header(3));
    append_unit(&mut stream, 0xb5, &p_picture_coding_extension());
    append_unit(&mut stream, 0x01, &neutral_p_field_slice([false, true]));
    append_unit(&mut stream, 0x02, &neutral_p_field_slice([true, false]));

    append_unit(&mut stream, 0x00, &b_picture_header(1));
    append_unit(&mut stream, 0xb5, &b_picture_coding_extension());
    append_unit(
        &mut stream,
        0x01,
        &neutral_b_field_slice(BPrediction::Bidirectional, [false, true], [true, false]),
    );
    append_unit(
        &mut stream,
        0x02,
        &neutral_b_field_slice(BPrediction::Bidirectional, [true, false], [false, true]),
    );

    append_unit(&mut stream, 0x00, &b_picture_header(2));
    append_unit(&mut stream, 0xb5, &b_picture_coding_extension());
    append_unit(
        &mut stream,
        0x01,
        &neutral_b_field_slice(BPrediction::Backward, [false; 2], [true, false]),
    );
    append_unit(
        &mut stream,
        0x02,
        &neutral_b_field_slice(BPrediction::Backward, [false; 2], [false, true]),
    );
    append_unit(&mut stream, 0xb7, &[]);
    stream
}

/// Packs I0 P3 B1 B2 with distinct top/bottom luma fields. P3 predicts both
/// destination fields from I0's bottom field. B1 then averages matching
/// forward I0 fields with P3 fields; B2 predicts backward from P3. This makes
/// B field selection and bidirectional averaging observable in exact samples.
pub fn patterned_i_p_b_b_field_prediction_stream() -> Vec<u8> {
    let config = FramePictureFixture::INTERLACED_FIELD_DCT;
    let mut stream = Vec::new();
    append_unit(&mut stream, 0xb3, &sequence_header());
    append_unit(&mut stream, 0xb5, &sequence_extension(false));
    append_unit(&mut stream, 0x00, &i_picture_header());
    append_unit(&mut stream, 0xb5, &picture_coding_extension(config));
    append_unit(&mut stream, 0x01, &patterned_i_slice(config));
    append_unit(&mut stream, 0x02, &patterned_i_slice(config));

    append_unit(&mut stream, 0x00, &p_picture_header(3));
    append_unit(&mut stream, 0xb5, &p_picture_coding_extension());
    append_unit(&mut stream, 0x01, &neutral_p_field_slice([true, true]));
    append_unit(&mut stream, 0x02, &neutral_p_field_slice([true, true]));

    append_unit(&mut stream, 0x00, &b_picture_header(1));
    append_unit(&mut stream, 0xb5, &b_picture_coding_extension());
    for code in [0x01, 0x02] {
        append_unit(
            &mut stream,
            code,
            &neutral_b_field_slice(BPrediction::Bidirectional, [false, true], [false, true]),
        );
    }

    append_unit(&mut stream, 0x00, &b_picture_header(2));
    append_unit(&mut stream, 0xb5, &b_picture_coding_extension());
    for code in [0x01, 0x02] {
        append_unit(
            &mut stream,
            code,
            &neutral_b_field_slice(BPrediction::Backward, [false; 2], [true, false]),
        );
    }
    append_unit(&mut stream, 0xb7, &[]);
    stream
}

/// Packs complete I0/P3 anchors and a bidirectional B1 slice truncated after
/// complete forward field motion and the backward second field-select bit. The
/// independently counted missing backward horizontal `motion_code` position is
/// returned with the stream.
pub fn truncated_b_backward_second_field_vector_stream() -> (Vec<u8>, u64) {
    let config = FramePictureFixture::INTERLACED_EXPLICIT_FRAME_DCT;
    let mut stream = Vec::new();
    append_unit(&mut stream, 0xb3, &sequence_header());
    append_unit(&mut stream, 0xb5, &sequence_extension(false));
    append_unit(&mut stream, 0x00, &i_picture_header());
    append_unit(&mut stream, 0xb5, &picture_coding_extension(config));
    append_unit(&mut stream, 0x01, &neutral_i_slice(config));
    append_unit(&mut stream, 0x02, &neutral_i_slice(config));
    append_unit(&mut stream, 0x00, &p_picture_header(3));
    append_unit(&mut stream, 0xb5, &p_picture_coding_extension());
    append_unit(&mut stream, 0x01, &neutral_p_field_slice([false, true]));
    append_unit(&mut stream, 0x02, &neutral_p_field_slice([true, false]));
    append_unit(&mut stream, 0x00, &b_picture_header(1));
    append_unit(&mut stream, 0xb5, &b_picture_coding_extension());

    let payload_offset = u64::try_from(stream.len() + 4).expect("fixture length fits u64");
    append_unit(
        &mut stream,
        0x01,
        &truncated_b_backward_second_field_vector_slice(),
    );
    append_unit(&mut stream, 0xb7, &[]);
    (stream, payload_offset + 3)
}

fn append_unit(stream: &mut Vec<u8>, start_code: u8, payload: &[u8]) {
    stream.extend_from_slice(&[0, 0, 1, start_code]);
    stream.extend_from_slice(payload);
}

fn sequence_header() -> Vec<u8> {
    sequence_header_for(16, 32)
}

fn sequence_header_for(width: u16, height: u16) -> Vec<u8> {
    let mut bits = LiteralBits::default();
    bits.push(u32::from(width), 12); // horizontal_size_value
    bits.push(u32::from(height), 12); // vertical_size_value
    bits.push(1, 4); // aspect_ratio_information: square samples
    bits.push(3, 4); // frame_rate_code: 25 Hz
    bits.push(1_000, 18); // bit_rate_value
    bits.push(1, 1); // marker_bit
    bits.push(112, 10); // vbv_buffer_size_value
    bits.push(0, 1); // constrained_parameters_flag
    bits.push(0, 1); // load_intra_quantiser_matrix
    bits.push(0, 1); // load_non_intra_quantiser_matrix
    bits.finish()
}

fn sequence_extension(progressive_sequence: bool) -> Vec<u8> {
    let mut bits = LiteralBits::default();
    bits.push(1, 4); // extension_start_code_identifier
    bits.push(0x48, 8); // Main Profile/Main Level
    bits.push(u32::from(progressive_sequence), 1);
    bits.push(1, 2); // chroma_format: 4:2:0
    bits.push(0, 2); // horizontal_size_extension
    bits.push(0, 2); // vertical_size_extension
    bits.push(0, 12); // bit_rate_extension
    bits.push(1, 1); // marker_bit
    bits.push(0, 8); // vbv_buffer_size_extension
    bits.push(0, 1); // low_delay
    bits.push(0, 2); // frame_rate_extension_n
    bits.push(0, 5); // frame_rate_extension_d
    bits.finish()
}

fn i_picture_header() -> Vec<u8> {
    let mut bits = LiteralBits::default();
    bits.push(0, 10); // temporal_reference
    bits.push(1, 3); // picture_coding_type: I
    bits.push(0xffff, 16); // vbv_delay
    bits.push(0, 1); // extra_bit_picture
    bits.finish()
}

fn p_picture_header(temporal_reference: u16) -> Vec<u8> {
    let mut bits = LiteralBits::default();
    bits.push(u32::from(temporal_reference), 10);
    bits.push(2, 3); // picture_coding_type: P
    bits.push(0xffff, 16); // vbv_delay
    bits.push(0, 1); // full_pel_forward_vector
    bits.push(7, 3); // forward_f_code compatibility field
    bits.push(0, 1); // extra_bit_picture
    bits.finish()
}

fn b_picture_header(temporal_reference: u16) -> Vec<u8> {
    let mut bits = LiteralBits::default();
    bits.push(u32::from(temporal_reference), 10);
    bits.push(3, 3); // picture_coding_type: B
    bits.push(0xffff, 16); // vbv_delay
    bits.push(0, 1); // full_pel_forward_vector
    bits.push(7, 3); // forward_f_code compatibility field
    bits.push(0, 1); // full_pel_backward_vector
    bits.push(7, 3); // backward_f_code compatibility field
    bits.push(0, 1); // extra_bit_picture
    bits.finish()
}

fn picture_coding_extension(config: FramePictureFixture) -> Vec<u8> {
    let mut bits = LiteralBits::default();
    bits.push(8, 4); // picture_coding_extension identifier
    for _ in 0..4 {
        bits.push(15, 4); // unused f_code values for an intact I picture
    }
    bits.push(0, 2); // intra_dc_precision: 8 bit
    bits.push(3, 2); // picture_structure: frame picture
    bits.push(u32::from(config.top_field_first), 1);
    bits.push(u32::from(config.frame_pred_frame_dct), 1);
    bits.push(0, 1); // concealment_motion_vectors
    bits.push(0, 1); // q_scale_type: linear
    bits.push(0, 1); // intra_vlc_format: Table B.14
    bits.push(0, 1); // alternate_scan: Figure 7-2
    bits.push(0, 1); // repeat_first_field
    bits.push(u32::from(config.progressive_frame), 1); // chroma_420_type
    bits.push(u32::from(config.progressive_frame), 1);
    bits.push(0, 1); // composite_display_flag
    bits.finish()
}

fn rejected_picture_coding_extension(control: RejectedPictureControl) -> Vec<u8> {
    let mut bits = LiteralBits::default();
    bits.push(8, 4); // picture_coding_extension identifier
    for _ in 0..4 {
        bits.push(15, 4); // unused f_code values for an intact I picture
    }
    bits.push(0, 2); // intra_dc_precision: 8 bit
    bits.push(
        if matches!(control, RejectedPictureControl::TopFieldPicture) {
            1
        } else {
            3
        },
        2,
    ); // picture_structure
    bits.push(1, 1); // top_field_first
    bits.push(0, 1); // frame_pred_frame_dct
    bits.push(0, 1); // concealment_motion_vectors
    bits.push(0, 1); // q_scale_type: linear
    bits.push(0, 1); // intra_vlc_format: Table B.14
    bits.push(0, 1); // alternate_scan: Figure 7-2
    bits.push(
        u32::from(matches!(control, RejectedPictureControl::RepeatFirstField)),
        1,
    );
    bits.push(
        u32::from(matches!(control, RejectedPictureControl::Chroma420Mismatch)),
        1,
    );
    bits.push(0, 1); // progressive_frame
    bits.push(0, 1); // composite_display_flag
    bits.finish()
}

fn p_picture_coding_extension() -> Vec<u8> {
    p_picture_coding_extension_with_top_field_first(true)
}

fn p_picture_coding_extension_with_concealment(concealment: bool) -> Vec<u8> {
    p_picture_coding_extension_with_options(true, concealment)
}

fn p_picture_coding_extension_with_top_field_first(top_field_first: bool) -> Vec<u8> {
    p_picture_coding_extension_with_options(top_field_first, false)
}

fn p_picture_coding_extension_with_options(top_field_first: bool, concealment: bool) -> Vec<u8> {
    let mut bits = LiteralBits::default();
    bits.push(8, 4); // picture_coding_extension identifier
    bits.push(1, 4); // forward horizontal f_code
    bits.push(1, 4); // forward vertical f_code
    bits.push(15, 4); // unused backward horizontal f_code
    bits.push(15, 4); // unused backward vertical f_code
    bits.push(0, 2); // intra_dc_precision: 8 bit
    bits.push(3, 2); // picture_structure: frame picture
    bits.push(u32::from(top_field_first), 1);
    bits.push(0, 1); // frame_pred_frame_dct
    bits.push(u32::from(concealment), 1);
    bits.push(0, 1); // q_scale_type: linear
    bits.push(0, 1); // intra_vlc_format: Table B.14
    bits.push(0, 1); // alternate_scan: Figure 7-2
    bits.push(0, 1); // repeat_first_field
    bits.push(0, 1); // chroma_420_type
    bits.push(0, 1); // progressive_frame
    bits.push(0, 1); // composite_display_flag
    bits.finish()
}

fn b_picture_coding_extension() -> Vec<u8> {
    let mut bits = LiteralBits::default();
    bits.push(8, 4); // picture_coding_extension identifier
    for _ in 0..4 {
        bits.push(1, 4); // forward/backward horizontal/vertical f_code
    }
    bits.push(0, 2); // intra_dc_precision: 8 bit
    bits.push(3, 2); // picture_structure: frame picture
    bits.push(1, 1); // top_field_first
    bits.push(0, 1); // frame_pred_frame_dct
    bits.push(0, 1); // concealment_motion_vectors
    bits.push(0, 1); // q_scale_type: linear
    bits.push(0, 1); // intra_vlc_format: Table B.14
    bits.push(0, 1); // alternate_scan: Figure 7-2
    bits.push(0, 1); // repeat_first_field
    bits.push(0, 1); // chroma_420_type
    bits.push(0, 1); // progressive_frame
    bits.push(0, 1); // composite_display_flag
    bits.finish()
}

fn neutral_i_slice(config: FramePictureFixture) -> Vec<u8> {
    neutral_i_slice_many(config, 1)
}

fn neutral_i_slice_many(config: FramePictureFixture, macroblock_count: usize) -> Vec<u8> {
    let mut bits = LiteralBits::default();
    bits.push(8, 5); // quantiser_scale_code
    bits.push(0, 1); // extra_bit_slice
    for _ in 0..macroblock_count {
        bits.push(1, 1); // macroblock_address_increment = 1, Table B.1
        bits.push(1, 1); // I macroblock_type = intra, Table B.2
        if let Some(field_dct) = config.dct_type {
            bits.push(u32::from(field_dct), 1);
        }
        push_neutral_intra_blocks(&mut bits);
    }
    bits.finish()
}

fn patterned_i_slice(config: FramePictureFixture) -> Vec<u8> {
    patterned_i_slice_many(config, 1)
}

fn patterned_i_slice_many(config: FramePictureFixture, macroblock_count: usize) -> Vec<u8> {
    let mut bits = LiteralBits::default();
    bits.push(8, 5); // quantiser_scale_code
    bits.push(0, 1); // extra_bit_slice
    for macroblock in 0..macroblock_count {
        bits.push(1, 1); // macroblock_address_increment = 1, Table B.1
        bits.push(1, 1); // I macroblock_type = intra, Table B.2
        bits.push(u32::from(config.dct_type.expect("checked by caller")), 1);
        push_patterned_intra_blocks(&mut bits, macroblock == 0);
    }
    bits.finish()
}

fn push_neutral_intra_blocks(bits: &mut LiteralBits) {
    for _ in 0..4 {
        bits.push(0b100, 3); // dct_dc_size_luminance = 0, Table B.12
        bits.push(0b10, 2); // end_of_block, Table B.14
    }
    for _ in 0..2 {
        bits.push(0b00, 2); // dct_dc_size_chrominance = 0, Table B.13
        bits.push(0b10, 2); // end_of_block, Table B.14
    }
}

fn push_patterned_intra_blocks(bits: &mut LiteralBits, predictor_was_reset: bool) {
    bits.push(0b1110, 4); // dct_dc_size_luminance = 5, Table B.12
    bits.push(
        if predictor_was_reset {
            0b00011
        } else {
            0b00001
        },
        5,
    );
    bits.push(0b10, 2); // -28 from reset or -30 from prior 130; result 100
    for _ in 0..3 {
        bits.push(0b110, 3); // dct_dc_size_luminance = 4, Table B.12
        bits.push(0b1010, 4); // signed differential +10
        bits.push(0b10, 2); // end_of_block, Table B.14
    }
    for _ in 0..2 {
        bits.push(0b00, 2); // dct_dc_size_chrominance = 0, Table B.13
        bits.push(0b10, 2); // end_of_block, Table B.14
    }
}

fn neutral_p_field_slice(field_select: [bool; 2]) -> Vec<u8> {
    neutral_p_field_slice_many(field_select, 1)
}

fn neutral_p_field_slice_many(field_select: [bool; 2], macroblock_count: usize) -> Vec<u8> {
    let mut bits = LiteralBits::default();
    bits.push(8, 5); // quantiser_scale_code
    bits.push(0, 1); // extra_bit_slice
    for _ in 0..macroblock_count {
        bits.push(1, 1); // macroblock_address_increment = 1, Table B.1
        push_zero_p_field_macroblock(&mut bits, field_select);
    }
    bits.finish()
}

fn neutral_p_field_skip_slice() -> Vec<u8> {
    let mut bits = LiteralBits::default();
    bits.push(8, 5); // quantiser_scale_code
    bits.push(0, 1); // extra_bit_slice
    bits.push(1, 1); // first macroblock_address_increment = 1
    push_zero_p_field_macroblock(&mut bits, [false, true]);
    bits.push(0b011, 3); // increment two: address one is skipped
    push_zero_p_field_macroblock(&mut bits, [true, false]);
    bits.finish()
}

fn push_zero_p_field_macroblock(bits: &mut LiteralBits, field_select: [bool; 2]) {
    bits.push(0b001, 3); // P macroblock: forward motion, Table B.3
    bits.push(0b01, 2); // frame-picture motion_type: field prediction
    push_zero_field_vectors(bits, field_select);
}

fn neutral_p_frame_slice() -> Vec<u8> {
    let mut bits = LiteralBits::default();
    bits.push(8, 5); // quantiser_scale_code
    bits.push(0, 1); // extra_bit_slice
    bits.push(1, 1); // macroblock_address_increment = 1, Table B.1
    bits.push(0b001, 3); // P macroblock: forward motion, Table B.3
    bits.push(0b10, 2); // frame-picture motion_type: frame prediction
    bits.push(1, 1); // horizontal motion_code = 0, Table B.10
    bits.push(1, 1); // vertical motion_code = 0, Table B.10
    bits.finish()
}

fn neutral_p_dual_prime_slice(top_macroblock_row: bool) -> Vec<u8> {
    let mut bits = LiteralBits::default();
    bits.push(8, 5); // quantiser_scale_code
    bits.push(0, 1); // extra_bit_slice
    bits.push(1, 1); // macroblock_address_increment = 1, Table B.1
    bits.push(0b001, 3); // P macroblock: forward motion, Table B.3
    bits.push(0b11, 2); // frame-picture dual-prime, Table 6-17
    bits.push(1, 1); // horizontal motion_code = 0, Table B.10
    bits.push(0, 1); // horizontal dmvector = 0, Table B.11
    bits.push(1, 1); // vertical motion_code = 0, Table B.10
    bits.push(if top_macroblock_row { 0b10 } else { 0b11 }, 2);
    // Vertical dmvector is +1 on the top row and -1 on the bottom row,
    // Table B.11, keeping each derived edge prediction in the coded frame.
    bits.finish()
}

fn b_forward_field_skip_slice() -> Vec<u8> {
    let mut bits = LiteralBits::default();
    bits.push(8, 5); // quantiser_scale_code
    bits.push(0, 1); // extra_bit_slice
    bits.push(1, 1); // first macroblock_address_increment = 1
    bits.push(0b0010, 4); // B forward-only macroblock, Table B.4
    bits.push(0b01, 2); // frame-picture motion_type: field prediction
    bits.push(0, 1); // top destination selects top source field
    bits.push(0b001, 3); // horizontal motion_code magnitude two
    bits.push(0, 1); // positive: +2 half-luma samples
    bits.push(1, 1); // vertical motion_code zero
    bits.push(1, 1); // bottom destination selects bottom source field
    bits.push(1, 1); // horizontal motion_code zero
    bits.push(1, 1); // vertical motion_code zero
    bits.push(0b011, 3); // increment two: address one is skipped
    bits.push(0b0010, 4); // B forward-only macroblock
    bits.push(0b01, 2); // field prediction
    bits.push(0, 1); // top selects top
    bits.push(0b001, 3); // horizontal differential magnitude two
    bits.push(1, 1); // negative: cancel inherited +2 PMV
    bits.push(1, 1); // vertical motion_code zero
    bits.push(1, 1); // bottom selects bottom
    bits.push(1, 1); // horizontal motion_code zero
    bits.push(1, 1); // vertical motion_code zero
    bits.finish()
}

fn p_intra_concealment_carry_slice() -> Vec<u8> {
    let mut bits = LiteralBits::default();
    bits.push(8, 5); // quantiser_scale_code
    bits.push(0, 1); // extra_bit_slice
    bits.push(1, 1); // first macroblock_address_increment = 1
    bits.push(0b00011, 5); // P intra macroblock, Table B.3
    bits.push(0, 1); // dct_type: frame DCT
    bits.push(0b001, 3); // concealment horizontal motion_code magnitude two
    bits.push(1, 1); // negative: -2 half-luma samples
    bits.push(1, 1); // concealment vertical motion_code zero
    bits.push(1, 1); // marker_bit
    push_neutral_intra_blocks(&mut bits);
    bits.push(1, 1); // next macroblock_address_increment = 1
    bits.push(0b001, 3); // P forward-only macroblock, Table B.3
    bits.push(0b10, 2); // frame prediction
    bits.push(1, 1); // zero horizontal differential inherits -2 PMV
    bits.push(1, 1); // zero vertical differential
    bits.finish()
}

fn truncated_second_field_vector_slice() -> Vec<u8> {
    let mut bits = LiteralBits::default();
    bits.push(8, 5); // quantiser_scale_code
    bits.push(0, 1); // extra_bit_slice
    bits.push(1, 1); // macroblock_address_increment = 1, Table B.1
    bits.push(0b001, 3); // P macroblock: forward motion, Table B.3
    bits.push(0b01, 2); // frame-picture motion_type: field prediction
    bits.push(0, 1); // first field_select: top
    bits.push(1, 1); // first horizontal motion_code = 0
    bits.push(1, 1); // first vertical motion_code = 0
    bits.push(1, 1); // second field_select: bottom
    // Exactly 16 bits have been emitted. The second horizontal and vertical
    // motion_code values are deliberately absent.
    bits.finish()
}

#[derive(Clone, Copy)]
enum BPrediction {
    Backward,
    Bidirectional,
}

fn neutral_b_field_slice(
    prediction: BPrediction,
    forward_select: [bool; 2],
    backward_select: [bool; 2],
) -> Vec<u8> {
    let mut bits = LiteralBits::default();
    bits.push(8, 5); // quantiser_scale_code
    bits.push(0, 1); // extra_bit_slice
    bits.push(1, 1); // macroblock_address_increment = 1, Table B.1
    match prediction {
        BPrediction::Backward => bits.push(0b010, 3),
        BPrediction::Bidirectional => bits.push(0b10, 2),
    }
    bits.push(0b01, 2); // frame-picture motion_type: field prediction
    if matches!(prediction, BPrediction::Bidirectional) {
        push_zero_field_vectors(&mut bits, forward_select);
    }
    push_zero_field_vectors(&mut bits, backward_select);
    bits.finish()
}

fn push_zero_field_vectors(bits: &mut LiteralBits, field_select: [bool; 2]) {
    for selected_bottom_field in field_select {
        bits.push(u32::from(selected_bottom_field), 1);
        bits.push(1, 1); // horizontal motion_code = 0, Table B.10
        bits.push(1, 1); // vertical motion_code = 0, Table B.10
    }
}

fn truncated_b_backward_second_field_vector_slice() -> Vec<u8> {
    let mut bits = LiteralBits::default();
    bits.push(8, 5); // quantiser_scale_code
    bits.push(0, 1); // extra_bit_slice
    bits.push(1, 1); // first address increment 1, Table B.1
    bits.push(0b10, 2); // B bidirectional macroblock, Table B.4
    bits.push(0b01, 2); // frame-picture motion_type: field prediction

    bits.push(0, 1); // forward first field_select: top
    bits.push(0b001, 3); // forward horizontal motion_code magnitude 2
    bits.push(0, 1); // positive sign
    bits.push(1, 1); // forward vertical motion_code = 0
    bits.push(1, 1); // forward second field_select: bottom
    bits.push(1, 1); // forward second horizontal motion_code = 0
    bits.push(1, 1); // forward second vertical motion_code = 0
    bits.push(1, 1); // backward first field_select: bottom
    bits.push(1, 1); // backward first horizontal motion_code = 0
    bits.push(1, 1); // backward first vertical motion_code = 0
    bits.push(0, 1); // backward second field_select: top
    // Exactly 24 bits have been emitted. The backward second horizontal and
    // vertical motion_code values are deliberately absent.
    bits.finish()
}
