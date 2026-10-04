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
