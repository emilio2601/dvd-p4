#![allow(dead_code)] // Each suite uses a subset of these test-only operations.

pub mod fixture_bits;
pub mod headers;

use dvd_p4_mpeg2::{
    DecodeProfiler, DecodeStatus, FinishProgress, FrameStore, InverseDctKernel,
    InverseQuantizationKernel, MotionCompensationKernel, Mpeg2Decoder, StreamingDecodeError,
    VideoEvent,
};

/// Test-only adapter that drives the public pull API while preserving callback-
/// based assertions local to the integration suite.
pub trait PullDecoderTestExt<Store>
where
    Store: FrameStore,
{
    fn push(
        &mut self,
        bytes: &[u8],
        emit: impl FnMut(VideoEvent<Store::SharedFrame>),
    ) -> Result<(), StreamingDecodeError<Store::Error>>;

    fn finish(
        &mut self,
        emit: impl FnMut(VideoEvent<Store::SharedFrame>),
    ) -> Result<(), StreamingDecodeError<Store::Error>>;
}

impl<Store, Profiler, Idct, Quantizer, MotionKernel> PullDecoderTestExt<Store>
    for Mpeg2Decoder<Store, Profiler, Idct, Quantizer, MotionKernel>
where
    Store: FrameStore,
    Profiler: DecodeProfiler,
    Idct: InverseDctKernel,
    Quantizer: InverseQuantizationKernel,
    MotionKernel: MotionCompensationKernel,
{
    fn push(
        &mut self,
        bytes: &[u8],
        mut emit: impl FnMut(VideoEvent<Store::SharedFrame>),
    ) -> Result<(), StreamingDecodeError<Store::Error>> {
        let mut remaining = bytes;
        loop {
            let progress = self.step(remaining)?;
            remaining = &remaining[progress.consumed..];
            match progress.status {
                DecodeStatus::Event(event) => emit(event),
                DecodeStatus::NeedInput => {
                    assert!(
                        remaining.is_empty(),
                        "NeedInput consumed the complete input"
                    );
                    return Ok(());
                }
                DecodeStatus::NeedFrame(layout) => {
                    panic!("test frame store was temporarily exhausted for {layout:?}")
                }
            }
        }
    }

    fn finish(
        &mut self,
        mut emit: impl FnMut(VideoEvent<Store::SharedFrame>),
    ) -> Result<(), StreamingDecodeError<Store::Error>> {
        loop {
            match self.finish_step()? {
                FinishProgress::Event(event) => emit(event),
                FinishProgress::Finished => return Ok(()),
                FinishProgress::NeedFrame(layout) => {
                    panic!("test frame store was temporarily exhausted for {layout:?}")
                }
            }
        }
    }
}

/// A sentinel-filled allocation makes unwritten output observable.
#[derive(Default)]
pub struct VecFrameStore;

impl FrameStore for VecFrameStore {
    type WritableFrame = Vec<u8>;
    type SharedFrame = Vec<u8>;
    type Error = core::convert::Infallible;

    fn try_allocate(
        &mut self,
        layout: dvd_p4_mpeg2::FrameLayout,
    ) -> Result<dvd_p4_mpeg2::FrameAllocation<Vec<u8>>, Self::Error> {
        Ok(dvd_p4_mpeg2::FrameAllocation::Ready(vec![
            0xee;
            layout
                .allocation_len(
                )
        ]))
    }

    fn freeze(&mut self, frame: Vec<u8>) -> Vec<u8> {
        frame
    }
}

pub fn fixture_bytes(hex: &str) -> Vec<u8> {
    hex.split_whitespace()
        .map(|byte| u8::from_str_radix(byte, 16).expect("fixture hex byte"))
        .collect()
}

pub fn append_unit(bytes: &mut Vec<u8>, code: u8, payload: &[u8]) -> u64 {
    bytes.extend_from_slice(&[0, 0, 1, code]);
    let offset = bytes.len() as u64;
    bytes.extend_from_slice(payload);
    offset
}

pub fn direct_unit(
    code: u8,
    payload_offset: u64,
    payload: &[u8],
) -> dvd_p4_mpeg2::StartCodeUnit<'_> {
    dvd_p4_mpeg2::StartCodeUnit {
        start_code: dvd_p4_mpeg2::StartCode {
            prefix_offset: payload_offset - 4,
            code,
            payload_offset,
        },
        payload,
    }
}

pub fn sequence_parameters(
    width: u16,
    height: u16,
    progressive_sequence: bool,
) -> dvd_p4_mpeg2::SequenceParameters {
    use dvd_p4_mpeg2::{
        AspectRatio, FrameRate, IntraQuantizerMatrix, NonIntraQuantizerMatrix, SequenceParameters,
        StreamPosition,
    };
    SequenceParameters {
        position: StreamPosition::byte(4),
        width,
        height,
        bit_rate_value: 1,
        vbv_buffer_size_value: 1,
        intra_quantizer_matrix: IntraQuantizerMatrix::DEFAULT,
        non_intra_quantizer_matrix: NonIntraQuantizerMatrix::DEFAULT,
        aspect_ratio: AspectRatio::Ratio4By3,
        progressive_sequence,
        frame_rate: FrameRate::Fps25,
        frame_rate_extension_n: 0,
        frame_rate_extension_d: 0,
        low_delay: false,
    }
}
