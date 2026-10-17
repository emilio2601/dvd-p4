//! Frame ownership probes and synchronous parallel-worker adapter.
#![allow(dead_code)]
use dvd_p4_mpeg2::{
    FrameLayout, FrameStore, ParallelSliceError, ParallelSliceJob, ParallelSliceResult,
    ParallelSliceWorker, ScalarInverseDct, ScalarInverseQuantization, ScalarMotionCompensation,
};
use std::sync::atomic::{AtomicU32, Ordering};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};

#[derive(Clone, Default)]
pub struct StoreCounts {
    pub allocations: usize,
    pub freezes: usize,
}

#[derive(Clone, Debug)]
pub struct SharedFrame(pub Arc<Vec<u8>>);

impl AsRef<[u8]> for SharedFrame {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

#[derive(Clone)]
pub struct CountingStore(pub Arc<Mutex<StoreCounts>>);

impl FrameStore for CountingStore {
    type WritableFrame = Vec<u8>;
    type SharedFrame = SharedFrame;
    type Error = Infallible;

    fn try_allocate(
        &mut self,
        layout: FrameLayout,
    ) -> Result<dvd_p4_mpeg2::FrameAllocation<Self::WritableFrame>, Self::Error> {
        self.0.lock().expect("counts lock").allocations += 1;
        Ok(dvd_p4_mpeg2::FrameAllocation::Ready(vec![
            0xee;
            layout
                .allocation_len(
                )
        ]))
    }

    fn freeze(&mut self, frame: Self::WritableFrame) -> Self::SharedFrame {
        self.0.lock().expect("counts lock").freezes += 1;
        SharedFrame(Arc::new(frame))
    }
}

#[derive(Default)]
pub struct TestSliceWorker {
    pub pending: Option<(ParallelSliceJob<Vec<u8>>, Vec<u8>)>,
    pub scratch: Vec<u8>,
    pub jobs: Arc<AtomicU32>,
    pub row_pattern: Option<&'static [bool]>,
}

impl ParallelSliceWorker<Vec<u8>> for TestSliceWorker {
    fn row_pattern(&self) -> Option<&[bool]> {
        self.row_pattern
    }

    fn submit(
        &mut self,
        job: ParallelSliceJob<Vec<u8>>,
        payload: &[u8],
    ) -> Result<(), ParallelSliceError> {
        assert!(self.pending.is_none());
        self.jobs.fetch_add(1, Ordering::Relaxed);
        self.pending = Some((job, payload.to_vec()));
        Ok(())
    }

    fn finish(
        &mut self,
        frame: &mut [u8],
        layout: FrameLayout,
        row: u16,
    ) -> Result<ParallelSliceResult, ParallelSliceError> {
        let (job, payload) = self.pending.take().expect("one pending slice");
        assert_eq!(job.slice.macroblock_row, row);
        if self.scratch.len() != layout.allocation_len() {
            self.scratch = vec![0xdd; layout.allocation_len()];
        }
        let result = job.decode(
            &payload,
            &mut self.scratch,
            &mut ScalarInverseQuantization,
            &mut ScalarInverseDct,
            &mut ScalarMotionCompensation,
        )?;
        for (plane, lines, stride) in [
            (0, 16, layout.y_stride),
            (layout.cb_offset, 8, layout.chroma_stride),
            (layout.cr_offset, 8, layout.chroma_stride),
        ] {
            for line in 0..lines {
                let index = plane + (usize::from(row) * lines + line) * stride;
                frame[index..index + stride].copy_from_slice(&self.scratch[index..index + stride]);
            }
        }
        Ok(result)
    }

    fn reset(&mut self) {
        self.pending = None;
    }
}

/// Run one complete semantic fixture; transport partitions have a separate owner.
pub fn decode_events(bytes: &[u8]) -> Vec<dvd_p4_mpeg2::VideoEvent<Vec<u8>>> {
    use crate::support::PullDecoderTestExt;
    let mut decoder = dvd_p4_mpeg2::Mpeg2Decoder::new(
        dvd_p4_mpeg2::DecodeLimits::default(),
        crate::support::VecFrameStore,
    );
    let mut events = Vec::new();
    decoder
        .push(bytes, |event| events.push(event))
        .expect("fixture bytes are valid");
    decoder
        .finish(|event| events.push(event))
        .expect("fixture stream is complete");
    events
}
