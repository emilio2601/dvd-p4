//! Project-generated Core feature frames test syntax and reconstruction.

use dvd_p4_dts::{CodedSubframe, CoreHeader, Sample, SubframeSideInfo};

#[test]
#[allow(clippy::large_stack_arrays)] // Fixed Core workspace.
fn generated_vq_frame_recovers_scaled_high_frequency_vector() {
    let frame = include_bytes!("../../../testdata/dts/vq-stereo.dts");
    let header = CoreHeader::parse(frame).unwrap();
    assert_eq!(header.frame.channel_arrangement, 2);
    assert_eq!(header.channels[0].high_frequency_vq_start, 1);
    let side = SubframeSideInfo::parse_first(frame, &header).unwrap();
    assert_eq!(side.scale_indices[0][1][0], Some(40));
    let coded = CodedSubframe::parse_first(frame, &header, &side).unwrap();
    assert_eq!(coded.vq_indices[0][1], Some(1));
    let mut bands = [[[0.0; 32]; 32]; dvd_p4_dts::MAX_PRIMARY_CHANNELS];
    coded.dequantize(&header, &side, &mut bands).unwrap();
    assert!((bands[0][1][0] + 7905.75).abs() < Sample::EPSILON);
    assert!((bands[0][1][1] + 3952.875).abs() < Sample::EPSILON);
}

#[test]
#[allow(clippy::large_stack_arrays)] // Fixed Core workspace.
fn generated_huffman_scale_frame_recovers_vq_vector() {
    let frame = include_bytes!("../../../testdata/dts/vq-huffman-stereo.dts");
    let header = CoreHeader::parse(frame).unwrap();
    assert_eq!(header.channels[0].scale_codebook, 0);
    let side = SubframeSideInfo::parse_first(frame, &header).unwrap();
    assert_eq!(side.scale_indices[0][1][0], Some(40));
    let coded = CodedSubframe::parse_first(frame, &header, &side).unwrap();
    let mut bands = [[[0.0; 32]; 32]; dvd_p4_dts::MAX_PRIMARY_CHANNELS];
    coded.dequantize(&header, &side, &mut bands).unwrap();
    assert!((bands[0][1][0] + 7905.75).abs() < Sample::EPSILON);
}

#[test]
#[allow(clippy::large_stack_arrays)] // Fixed Core workspace.
fn generated_joint_frame_copies_scaled_source_band() {
    let frame = include_bytes!("../../../testdata/dts/joint-stereo.dts");
    let header = CoreHeader::parse(frame).unwrap();
    assert_eq!(header.channels[1].joint_source, Some(0));
    let side = SubframeSideInfo::parse_first(frame, &header).unwrap();
    assert_eq!(side.joint_scale_indices[1][2], Some(69));
    let coded = CodedSubframe::parse_first(frame, &header, &side).unwrap();
    let mut bands = [[[0.0; 32]; 32]; dvd_p4_dts::MAX_PRIMARY_CHANNELS];
    coded.dequantize(&header, &side, &mut bands).unwrap();
    assert!(bands[0][2][0].abs() > 1.0);
    assert!((bands[1][2][0] / bands[0][2][0] - 1.3335).abs() < 0.002);
}

#[test]
#[allow(clippy::large_stack_arrays)] // Fixed Core workspace.
#[allow(clippy::float_cmp)] // Equal coded vectors cancel exactly.
fn generated_sum_difference_frame_makes_right_channel_silent() {
    let frame = include_bytes!("../../../testdata/dts/sumdiff-stereo.dts");
    let header = CoreHeader::parse(frame).unwrap();
    assert_eq!(header.frame.channel_arrangement, 3);
    let side = SubframeSideInfo::parse_first(frame, &header).unwrap();
    let coded = CodedSubframe::parse_first(frame, &header, &side).unwrap();
    let mut bands = [[[0.0; 32]; 32]; dvd_p4_dts::MAX_PRIMARY_CHANNELS];
    coded.dequantize(&header, &side, &mut bands).unwrap();
    assert!((bands[0][1][0] + 15811.5).abs() < Sample::EPSILON);
    assert_eq!(bands[1][1][0], 0.0);
}

#[test]
#[allow(clippy::large_stack_arrays)] // Fixed Core workspace.
#[allow(clippy::float_cmp)] // Equal coded vectors cancel exactly.
fn flagged_sum_difference_frames_reverse_front_and_surround_pairs() {
    for (path, surround, left, right) in [
        (
            &include_bytes!("../../../testdata/dts/front-sumdiff-stereo.dts")[..],
            false,
            0,
            1,
        ),
        (
            &include_bytes!("../../../testdata/dts/surround-sumdiff-quad.dts")[..],
            true,
            2,
            3,
        ),
    ] {
        let header = CoreHeader::parse(path).unwrap();
        assert_eq!(header.front_sum_difference, !surround);
        assert_eq!(header.surround_sum_difference, surround);
        let side = SubframeSideInfo::parse_first(path, &header).unwrap();
        let coded = CodedSubframe::parse_first(path, &header, &side).unwrap();
        let mut bands = [[[0.0; 32]; 32]; dvd_p4_dts::MAX_PRIMARY_CHANNELS];
        coded.dequantize(&header, &side, &mut bands).unwrap();
        assert_eq!(bands[left][1][0], -15811.5);
        assert_eq!(bands[right][1][0], 0.0);
    }
}
