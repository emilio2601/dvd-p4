//! Caller-owned second-core progressive slice execution.
#![allow(unsafe_code)]

use std::{
    io,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, JoinHandle},
};

use dvd_p4_frame_pool::PooledFrame;
use dvd_p4_mpeg2::{
    FrameLayout, ParallelSliceError, ParallelSliceJob, ParallelSliceResult, ParallelSliceWorker,
};

use crate::{
    idct_pie::PieQ15InverseDct, motion_pie::PieMotionCompensation, psram::PsramBuffer,
    quant_pie::PieInverseQuantization,
};

type SharedFrame = PooledFrame<PsramBuffer>;
const WORKER_STACK_BYTES: usize = 48 * 1024;
const UNIT_BYTES: usize = 16_416;
static IDLE_WORKER: Mutex<Option<P4ParallelSliceWorker>> = Mutex::new(None);
static COPY_ALIGNMENT_REPORTED: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    fn dvd_p4_pie_copy_bytes(destination: *mut u8, source: *const u8, len: u32);
}

struct SliceCommand {
    job: ParallelSliceJob<SharedFrame>,
    unit: PsramBuffer,
    unit_len: usize,
    frame: PsramBuffer,
}

struct SliceCompleted {
    result: Result<ParallelSliceResult, ParallelSliceError>,
    unit: PsramBuffer,
    frame: PsramBuffer,
}

/// One outstanding slice overlaps with serial decoding of the next row.
pub struct P4ParallelSliceWorker {
    commands: SyncSender<SliceCommand>,
    completed: Receiver<SliceCompleted>,
    unit: Option<PsramBuffer>,
    frame: Option<PsramBuffer>,
    pending: bool,
    task_handle: usize,
    handle: Option<JoinHandle<()>>,
}

/// Reuses the worker task after a decoder is replaced by a seek or restart.
pub struct ReusableSliceWorker(Option<P4ParallelSliceWorker>, Option<&'static [bool]>);

impl ReusableSliceWorker {
    pub fn try_new(row_pattern: Option<&'static [bool]>) -> Result<Self, String> {
        if let Some(worker) = IDLE_WORKER.lock().unwrap().take() {
            return Ok(Self(Some(worker), row_pattern));
        }
        P4ParallelSliceWorker::try_new().map(|worker| Self(Some(worker), row_pattern))
    }
}

impl ParallelSliceWorker<SharedFrame> for ReusableSliceWorker {
    fn row_pattern(&self) -> Option<&[bool]> {
        self.1
    }

    fn submit(
        &mut self,
        job: ParallelSliceJob<SharedFrame>,
        payload: &[u8],
    ) -> Result<(), ParallelSliceError> {
        self.0
            .as_mut()
            .expect("worker lease is live")
            .submit(job, payload)
    }

    fn finish(
        &mut self,
        frame: &mut [u8],
        layout: FrameLayout,
        row: u16,
    ) -> Result<ParallelSliceResult, ParallelSliceError> {
        self.0
            .as_mut()
            .expect("worker lease is live")
            .finish(frame, layout, row)
    }

    fn reset(&mut self) {
        self.0.as_mut().expect("worker lease is live").reset();
    }
}

impl Drop for ReusableSliceWorker {
    fn drop(&mut self) {
        let Some(mut worker) = self.0.take() else {
            return;
        };
        worker.reset();
        if worker.pending || worker.unit.is_none() {
            return;
        }
        let mut idle = IDLE_WORKER.lock().unwrap();
        if idle.is_none() {
            *idle = Some(worker);
        }
    }
}

impl P4ParallelSliceWorker {
    /// Creates a pinned, low-priority worker with a PSRAM stack.
    pub fn try_new() -> Result<Self, String> {
        validate_copy()?;
        let unit = PsramBuffer::try_allocate(UNIT_BYTES)
            .map_err(|error| format!("parallel slice input: {error}"))?;
        let (commands, command_rx) = mpsc::sync_channel(1);
        let (completed_tx, completed) = mpsc::sync_channel(1);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let handle = spawn_worker(command_rx, completed_tx, ready_tx)
            .map_err(|error| format!("parallel slice thread: {error}"))?;
        let task_handle = ready_rx
            .recv()
            .map_err(|_| "parallel slice worker did not start".to_string())?;
        Ok(Self {
            commands,
            completed,
            unit: Some(unit),
            frame: None,
            pending: false,
            task_handle,
            handle: Some(handle),
        })
    }

    fn reclaim(&mut self) -> Result<SliceCompleted, ParallelSliceError> {
        if !self.pending {
            return Err(ParallelSliceError::Unavailable);
        }
        let completed = self
            .completed
            .recv()
            .map_err(|_| ParallelSliceError::Unavailable)?;
        self.set_priority(1);
        self.pending = false;
        Ok(completed)
    }

    fn set_priority(&self, priority: u32) {
        // SAFETY: `task_handle` was sent by the live worker after it started.
        // The worker is joined only after this owner stops using the handle.
        unsafe {
            esp_idf_svc::sys::vTaskPrioritySet(self.task_handle as *mut _, priority);
        }
    }
}

impl ParallelSliceWorker<SharedFrame> for P4ParallelSliceWorker {
    fn submit(
        &mut self,
        job: ParallelSliceJob<SharedFrame>,
        payload: &[u8],
    ) -> Result<(), ParallelSliceError> {
        if self.pending || payload.len() > UNIT_BYTES {
            return Err(ParallelSliceError::Unavailable);
        }
        let mut unit = self.unit.take().ok_or(ParallelSliceError::Unavailable)?;
        unit.as_mut()[..payload.len()].copy_from_slice(payload);
        if self.frame.as_ref().map(AsRef::as_ref).map(<[u8]>::len)
            != Some(job.layout.allocation_len())
        {
            self.frame = Some(
                PsramBuffer::try_allocate_aligned(job.layout.allocation_len(), 16)
                    .map_err(|_| ParallelSliceError::Unavailable)?,
            );
        }
        let frame = self.frame.take().ok_or(ParallelSliceError::Unavailable)?;
        self.commands
            .send(SliceCommand {
                job,
                unit,
                unit_len: payload.len(),
                frame,
            })
            .map_err(|_| ParallelSliceError::Unavailable)?;
        self.pending = true;
        self.set_priority(2);
        Ok(())
    }

    fn finish(
        &mut self,
        frame: &mut [u8],
        layout: FrameLayout,
        row: u16,
    ) -> Result<ParallelSliceResult, ParallelSliceError> {
        if !self.pending {
            return Err(ParallelSliceError::Unavailable);
        }
        let completed = self
            .completed
            .recv()
            .map_err(|_| ParallelSliceError::Unavailable)?;
        self.pending = false;
        let result = completed.result;
        if result.is_ok() {
            copy_row(layout, row, completed.frame.as_ref(), frame)?;
        }
        self.unit = Some(completed.unit);
        self.frame = Some(completed.frame);
        result
    }

    fn reset(&mut self) {
        if self.pending
            && let Ok(completed) = self.reclaim()
        {
            self.set_priority(1);
            self.unit = Some(completed.unit);
            self.frame = Some(completed.frame);
        }
    }
}

impl Drop for P4ParallelSliceWorker {
    fn drop(&mut self) {
        // Closing the command sender lets the worker leave after its current
        // bounded slice. A completed result fits in the one-slot return queue.
        let (replacement, _receiver) = mpsc::sync_channel(1);
        drop(std::mem::replace(&mut self.commands, replacement));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn worker_loop(
    commands: Receiver<SliceCommand>,
    completed: SyncSender<SliceCompleted>,
    ready: SyncSender<usize>,
) {
    crate::playback_engine::set_task_priority(1);
    // SAFETY: obtains the calling worker's FreeRTOS task handle. It stays
    // valid until the owner drops the sender and joins this worker.
    let handle = unsafe { esp_idf_svc::sys::xTaskGetCurrentTaskHandle() };
    if ready.send(handle as usize).is_err() {
        return;
    }
    let mut quantizer = PieInverseQuantization::default();
    let mut idct = PieQ15InverseDct;
    let mut motion = PieMotionCompensation;
    while let Ok(mut command) = commands.recv() {
        let result = command.job.decode(
            &command.unit.as_ref()[..command.unit_len],
            command.frame.as_mut(),
            &mut quantizer,
            &mut idct,
            &mut motion,
        );
        if completed
            .send(SliceCompleted {
                result,
                unit: command.unit,
                frame: command.frame,
            })
            .is_err()
        {
            break;
        }
    }
}

fn spawn_worker(
    commands: Receiver<SliceCommand>,
    completed: SyncSender<SliceCompleted>,
    ready: SyncSender<usize>,
) -> io::Result<JoinHandle<()>> {
    let original = unsafe { esp_idf_svc::sys::esp_pthread_get_default_config() };
    let mut config = original;
    config.pin_to_core = 1;
    config.stack_alloc_caps =
        esp_idf_svc::sys::MALLOC_CAP_SPIRAM | esp_idf_svc::sys::MALLOC_CAP_8BIT;
    // SAFETY: This changes only the calling task's next pthread creation.
    if unsafe { esp_idf_svc::sys::esp_pthread_set_cfg(&config) } != 0 {
        return Err(io::Error::other("configure parallel slice worker"));
    }
    let worker = thread::Builder::new()
        .name("slice-rows".into())
        .stack_size(WORKER_STACK_BYTES)
        .spawn(move || worker_loop(commands, completed, ready));
    // SAFETY: Restore the calling task's pthread defaults after the spawn.
    assert_eq!(
        unsafe { esp_idf_svc::sys::esp_pthread_set_cfg(&original) },
        0
    );
    worker
}

fn copy_row(
    layout: FrameLayout,
    row: u16,
    source: &[u8],
    target: &mut [u8],
) -> Result<(), ParallelSliceError> {
    if source.len() < layout.allocation_len()
        || target.len() < layout.allocation_len()
        || row >= layout.coded_height / 16
    {
        return Err(ParallelSliceError::Unavailable);
    }
    if !COPY_ALIGNMENT_REPORTED.swap(true, Ordering::Relaxed) {
        log::info!(
            "parallel_slice_copy_alignment source={} destination={}",
            (source.as_ptr() as usize) & 15,
            (target.as_ptr() as usize) & 15,
        );
    }
    let row = usize::from(row);
    let y_first = row * 16 * layout.y_stride;
    let y_last = y_first + 16 * layout.y_stride;
    copy_bytes(&mut target[y_first..y_last], &source[y_first..y_last]);
    let chroma_row = row * 8 * layout.chroma_stride;
    let chroma_len = 8 * layout.chroma_stride;
    for plane in [layout.cb_offset, layout.cr_offset] {
        let first = plane + chroma_row;
        let last = first + chroma_len;
        copy_bytes(&mut target[first..last], &source[first..last]);
    }
    Ok(())
}

fn copy_bytes(destination: &mut [u8], source: &[u8]) {
    assert_eq!(destination.len(), source.len());
    let aligned = ((source.as_ptr() as usize) | (destination.as_ptr() as usize)) & 15 == 0;
    let vector_len = if aligned { source.len() & !127 } else { 0 };
    if vector_len != 0 {
        // SAFETY: the slices are disjoint, have equal lengths, and the vector
        // prefix is a multiple of 128, and both addresses are 16-byte aligned.
        // The PIE routine restores its configuration before returning.
        unsafe {
            dvd_p4_pie_copy_bytes(
                destination.as_mut_ptr(),
                source.as_ptr(),
                u32::try_from(vector_len).expect("a frame row fits u32"),
            );
        }
    }
    destination[vector_len..].copy_from_slice(&source[vector_len..]);
}

fn validate_copy() -> Result<(), String> {
    let mut source = [0_u8; 400];
    for (index, byte) in source.iter_mut().enumerate() {
        *byte = (index as u8).wrapping_mul(37).wrapping_add(11);
    }
    for source_offset in 0..4 {
        for destination_offset in 0..4 {
            for len in [16, 32, 64, 128, 256, 384] {
                let mut actual = [0xa5_u8; 400];
                let mut expected = actual;
                copy_bytes(
                    &mut actual[destination_offset..destination_offset + len],
                    &source[source_offset..source_offset + len],
                );
                expected[destination_offset..destination_offset + len]
                    .copy_from_slice(&source[source_offset..source_offset + len]);
                if actual != expected {
                    return Err(format!(
                        "PIE row copy mismatch: source_offset={source_offset} destination_offset={destination_offset} len={len}"
                    ));
                }
            }
        }
    }
    let mut psram_source =
        PsramBuffer::try_allocate_aligned(512, 16).map_err(|error| error.to_string())?;
    let mut psram_target =
        PsramBuffer::try_allocate_aligned(512, 16).map_err(|error| error.to_string())?;
    for (index, byte) in psram_source.as_mut().iter_mut().enumerate() {
        *byte = (index as u8).wrapping_mul(37).wrapping_add(11);
    }
    psram_target.as_mut().fill(0xa5);
    copy_bytes(psram_target.as_mut(), psram_source.as_ref());
    if psram_target.as_ref() != psram_source.as_ref() {
        return Err("PIE PSRAM row copy mismatch".into());
    }
    Ok(())
}
