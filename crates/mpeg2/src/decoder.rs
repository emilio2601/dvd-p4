//! Streaming reconstruction of Main Profile 4:2:0 I/P/B frame pictures and
//! field-picture pairs from
//! ITU-T H.262 (02/2000), clauses 6.1.1.4, 6.1.2, 6.1.2.2, 6.2.3.7,
//! 6.2.3.2, 6.2.4 through 6.2.6, 6.3.11, 6.3.16 through 6.3.18,
//! 7.1 through 7.4, and Table 8-5.

use alloc::boxed::Box;

use crate::{
    CodedFrameSyntax, CodedPictureInfo, CodedPictureRange, DecodeError, DecodeLimits,
    DecodeProfileStage, DecodeProfiler, FrameAllocation, FrameLayout, FrameStore, HeaderTraceEvent,
    IntraQuantizerMatrix, IntraSliceDecodeError, InverseDctKernel, InverseQuantizationKernel,
    MalformedError, MalformedKind, MotionCompensationKernel, NoopDecodeProfiler,
    PictureBlockCodingOptions, PictureCodingExtension, PictureHeader, PictureStructure,
    PresentationInfo, QuantizerScaleType, ScalarInverseDct, ScalarInverseQuantization,
    ScalarMotionCompensation, SequenceParameters, StartCode, StartCodeUnit, StartCodeUnitAssembler,
    StreamPosition, SyntaxContext, VideoFormat,
    anchor_reorder::{AnchorReorder, ReferenceError},
    b_slice::{
        BidirectionalReferences, BidirectionalSliceContext,
        decode_prepared_progressive_b_slice_profiled,
    },
    field_slice::{
        FieldPredictedSliceContext, PFieldReferences, decode_prepared_b_field_slice,
        decode_prepared_p_field_slice, parse_field_predicted_slice_start,
    },
    intra_slice::decode_prepared_intra_slice_profiled,
    macroblock::parse_intra_slice_start_for_picture,
    motion::FrameMotionFCode,
    output::{field_pair_presentation, frame_presentation},
    p_slice::{PredictedSliceContext, decode_prepared_progressive_p_slice_profiled},
    parallel_slice::{
        ParallelSliceError, ParallelSliceJob, ParallelSliceReferences, ParallelSliceWorker,
    },
    predicted_slice::{PredictedSliceStart, parse_predicted_slice_start},
    stream::HeaderState,
};

/// Failure while incrementally reconstructing supported pictures.
#[derive(Debug)]
pub enum StreamingDecodeError<AllocationError> {
    /// Invalid, incomplete, limited, or unsupported elementary-stream syntax.
    Stream(DecodeError),
    /// The caller's frame store rejected a checked layout.
    Allocation {
        /// Picture-coding extension whose validated picture required storage.
        position: StreamPosition,
        /// Platform-specific allocation failure.
        error: AllocationError,
    },
    /// Slice coefficient decoding or macroblock reconstruction failed.
    IntraSlice(IntraSliceDecodeError),
    /// A predicted frame-picture slice failed during syntax or reconstruction.
    PredictedSlice(crate::PredictedSliceDecodeError),
    /// A predicted picture appeared before a required anchor was available.
    ReferenceUnavailable {
        /// Position of the predicted picture coding type.
        position: StreamPosition,
    },
    /// A caller-owned progressive slice worker failed.
    ParallelSliceWorker(ParallelSliceError),
}

impl<AllocationError> From<DecodeError> for StreamingDecodeError<AllocationError> {
    fn from(error: DecodeError) -> Self {
        Self::Stream(error)
    }
}

impl<AllocationError> From<IntraSliceDecodeError> for StreamingDecodeError<AllocationError> {
    fn from(error: IntraSliceDecodeError) -> Self {
        Self::IntraSlice(error)
    }
}

impl<AllocationError> From<crate::PredictedSliceDecodeError>
    for StreamingDecodeError<AllocationError>
{
    fn from(error: crate::PredictedSliceDecodeError) -> Self {
        Self::PredictedSlice(error)
    }
}

/// One complete decoded frame with an owned immutable storage handle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecodedFrame<Frame> {
    /// One frame picture or both field pictures in coded order.
    pub syntax: CodedFrameSyntax,
    /// Visible and macroblock-rounded frame layout.
    pub layout: FrameLayout,
    /// Complete immutable Y, Cb, and Cr storage handle.
    pub frame: Frame,
    /// Normative output cadence and exact duration.
    pub presentation: PresentationInfo,
}

/// Ordered decoder output independent of platform I/O and clocks.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VideoEvent<Frame> {
    /// A validated sequence changed the decoded frame format.
    FormatChanged(VideoFormat),
    /// A complete decoded frame in normative presentation order.
    Frame(DecodedFrame<Frame>),
    /// The elementary stream ended explicitly or at clean EOF.
    StreamEnded {
        /// Position of the sequence-end prefix or clean EOF.
        position: StreamPosition,
        /// Syntax condition that ended the stream.
        reason: StreamEndReason,
    },
}

/// Why a complete elementary stream ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StreamEndReason {
    /// An MPEG-2 sequence-end start code was consumed.
    SequenceEndCode,
    /// Clean EOF followed a complete final picture.
    CleanEof,
}

/// Result of one pull-based decoder step.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecodeProgress<Frame> {
    /// Prefix of the supplied input consumed by this step.
    pub consumed: usize,
    /// Reason the step yielded to the caller.
    pub status: DecodeStatus<Frame>,
}

/// Yield status from one decoder step.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DecodeStatus<Frame> {
    /// All supplied bytes were accepted without producing an output event.
    NeedInput,
    /// Exactly one ordered decoder event is ready.
    Event(VideoEvent<Frame>),
    /// A validated picture is waiting for writable storage of this layout.
    NeedFrame(FrameLayout),
}

/// Yield status while finalizing clean EOF.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FinishProgress<Frame> {
    /// Exactly one ordered decoder event is ready.
    Event(VideoEvent<Frame>),
    /// EOF processing is waiting for writable storage of this layout.
    NeedFrame(FrameLayout),
    /// The final stream-ended event and every preceding event were delivered.
    Finished,
}

/// Bounded incremental decoder for the supported complete-frame I/P/B subset.
///
/// Input is assembled into bounded start-code units. Full frames are obtained
/// through the caller's [`FrameStore`] and remain uniquely writable until a
/// non-slice start code terminates the current picture. Completion freezes the
/// storage. I/P anchors are retained and published in presentation order; B
/// pictures are published immediately and are never retained as references.
///
/// A decoder must not be reused after any returned error.
pub struct Mpeg2Decoder<
    Store,
    Profiler = NoopDecodeProfiler,
    Idct = ScalarInverseDct,
    Quantizer = ScalarInverseQuantization,
    MotionKernel = ScalarMotionCompensation,
> where
    Store: FrameStore,
    Profiler: DecodeProfiler,
    Idct: InverseDctKernel,
    Quantizer: InverseQuantizationKernel,
    MotionKernel: MotionCompensationKernel,
{
    assembler: Option<StartCodeUnitAssembler>,
    state: DecoderState<Store>,
    events: EventSpill<Store::SharedFrame>,
    finished_position: u64,
    eof_processed: bool,
    profiler: Profiler,
    idct: Idct,
    quantizer: Quantizer,
    motion_kernel: MotionKernel,
    parallel_worker: Option<Box<dyn ParallelSliceWorker<Store::SharedFrame>>>,
}

impl<Store>
    Mpeg2Decoder<
        Store,
        NoopDecodeProfiler,
        ScalarInverseDct,
        ScalarInverseQuantization,
        ScalarMotionCompensation,
    >
where
    Store: FrameStore,
{
    /// Creates a streaming decoder with explicit bounds and allocation policy.
    #[must_use]
    pub const fn new(limits: DecodeLimits, frame_store: Store) -> Self {
        Self::new_profiled(limits, frame_store, NoopDecodeProfiler)
    }
}

impl<Store, Profiler>
    Mpeg2Decoder<
        Store,
        Profiler,
        ScalarInverseDct,
        ScalarInverseQuantization,
        ScalarMotionCompensation,
    >
where
    Store: FrameStore,
    Profiler: DecodeProfiler,
{
    /// Creates a streaming decoder with a caller-owned stage observer.
    #[must_use]
    pub const fn new_profiled(
        limits: DecodeLimits,
        frame_store: Store,
        profiler: Profiler,
    ) -> Self {
        Self::new_profiled_with_idct(limits, frame_store, profiler, ScalarInverseDct)
    }
}

impl<Store, Profiler, Idct>
    Mpeg2Decoder<Store, Profiler, Idct, ScalarInverseQuantization, ScalarMotionCompensation>
where
    Store: FrameStore,
    Profiler: DecodeProfiler,
    Idct: InverseDctKernel,
{
    /// Creates a streaming decoder with caller-owned stage observation and IDCT policy.
    #[must_use]
    pub const fn new_profiled_with_idct(
        limits: DecodeLimits,
        frame_store: Store,
        profiler: Profiler,
        idct: Idct,
    ) -> Self {
        Self::new_profiled_with_kernels(
            limits,
            frame_store,
            profiler,
            idct,
            ScalarInverseQuantization,
        )
    }
}

impl<Store, Profiler, Idct, Quantizer>
    Mpeg2Decoder<Store, Profiler, Idct, Quantizer, ScalarMotionCompensation>
where
    Store: FrameStore,
    Profiler: DecodeProfiler,
    Idct: InverseDctKernel,
    Quantizer: InverseQuantizationKernel,
{
    /// Creates a decoder with caller-owned observation, IDCT, and inverse quantization.
    #[must_use]
    pub const fn new_profiled_with_kernels(
        limits: DecodeLimits,
        frame_store: Store,
        profiler: Profiler,
        idct: Idct,
        quantizer: Quantizer,
    ) -> Self {
        Self::new_profiled_with_all_kernels(
            limits,
            frame_store,
            profiler,
            idct,
            quantizer,
            ScalarMotionCompensation,
        )
    }
}

impl<Store, Profiler, Idct, Quantizer, MotionKernel>
    Mpeg2Decoder<Store, Profiler, Idct, Quantizer, MotionKernel>
where
    Store: FrameStore,
    Profiler: DecodeProfiler,
    Idct: InverseDctKernel,
    Quantizer: InverseQuantizationKernel,
    MotionKernel: MotionCompensationKernel,
{
    /// Creates a decoder with caller-owned observation and all kernel policies.
    #[must_use]
    pub const fn new_profiled_with_all_kernels(
        limits: DecodeLimits,
        frame_store: Store,
        profiler: Profiler,
        idct: Idct,
        quantizer: Quantizer,
        motion_kernel: MotionKernel,
    ) -> Self {
        Self {
            assembler: Some(StartCodeUnitAssembler::new(limits.max_unit_bytes)),
            state: DecoderState::new(limits, frame_store),
            events: EventSpill::new(),
            finished_position: 0,
            eof_processed: false,
            profiler,
            idct,
            quantizer,
            motion_kernel,
            parallel_worker: None,
        }
    }

    /// Enables a caller-owned worker for selected progressive slice rows.
    /// Field pictures continue to use the serial decoder.
    pub fn set_parallel_slice_worker(
        &mut self,
        worker: Box<dyn ParallelSliceWorker<Store::SharedFrame>>,
    ) {
        self.parallel_worker = Some(worker);
    }

    /// Forgets every parsed header, half-assembled picture, anchor, and
    /// pending event so the next input is treated as the start of a stream,
    /// keeping the frame store and kernels. Used to resume after a skipped
    /// read or a corrupt unit.
    pub fn reset(&mut self) {
        if let Some(worker) = self.parallel_worker.as_mut() {
            worker.reset();
        }
        self.profiler.stream_reset();
        let limits = self.state.limits;
        self.assembler = Some(StartCodeUnitAssembler::new(limits.max_unit_bytes));
        self.state.header = HeaderState::new(limits);
        self.state.pending_format = None;
        self.state.assembly = FrameAssembly::Idle;
        self.state.anchors = AnchorReorder::new();
        self.events = EventSpill::new();
        self.finished_position = 0;
        self.eof_processed = false;
    }

    /// Returns the decoder's stage observer.
    #[must_use]
    pub const fn profiler(&self) -> &Profiler {
        &self.profiler
    }

    /// Current start-code payload storage for platform memory diagnostics.
    pub fn unit_storage_address_and_capacity(&self) -> Option<(usize, usize)> {
        self.assembler
            .as_ref()
            .map(StartCodeUnitAssembler::storage_address_and_capacity)
    }

    /// Returns the decoder's mutable stage observer.
    pub fn profiler_mut(&mut self) -> &mut Profiler {
        &mut self.profiler
    }

    /// Consumes the decoder and returns its stage observer.
    #[must_use]
    pub fn into_profiler(self) -> Profiler {
        self.profiler
    }

    /// Absolute offset immediately following all accepted input.
    #[must_use]
    pub fn position(&self) -> u64 {
        self.assembler
            .as_ref()
            .map_or(self.finished_position, StartCodeUnitAssembler::position)
    }

    /// Advances decoding until one event, temporary frame exhaustion, or input
    /// exhaustion is observed.
    ///
    /// At most one event is returned. `consumed` identifies the exact input
    /// prefix accepted by this call; callers must resubmit the remaining suffix.
    /// A [`DecodeStatus::NeedFrame`] result consumes no additional input on
    /// subsequent retries until the store supplies the retained layout.
    ///
    /// # Errors
    ///
    /// Returns a permanent stream, allocation, slice, reconstruction, or
    /// coverage error. The decoder must not be reused after an error.
    ///
    /// # Panics
    ///
    /// Panics if called after EOF finalization has begun through
    /// [`Self::finish_step`].
    pub fn step(
        &mut self,
        bytes: &[u8],
    ) -> Result<DecodeProgress<Store::SharedFrame>, StreamingDecodeError<Store::Error>> {
        if let Some(event) = self.events.pop() {
            return Ok(DecodeProgress {
                consumed: 0,
                status: DecodeStatus::Event(event),
            });
        }
        if let Some(layout) = self.state.retry_pending_allocation()? {
            return Ok(DecodeProgress {
                consumed: 0,
                status: DecodeStatus::NeedFrame(layout),
            });
        }

        let mut consumed = 0;
        while consumed < bytes.len() {
            let assembler = self
                .assembler
                .as_mut()
                .expect("step cannot follow EOF finalization");
            let state = &mut self.state;
            let events = &mut self.events;
            let profiler = &mut self.profiler;
            let idct = &mut self.idct;
            let quantizer = &mut self.quantizer;
            let motion_kernel = &mut self.motion_kernel;
            let parallel_worker = &mut self.parallel_worker;
            let mut decode_error = None;
            let step_consumed = assembler
                .push_one_with_boundary(&bytes[consumed..], |unit, boundary| {
                    if decode_error.is_none() {
                        profiler.begin(DecodeProfileStage::UnitProcess);
                        let result = state.process_unit(
                            unit,
                            Some(boundary),
                            profiler,
                            quantizer,
                            idct,
                            motion_kernel,
                            parallel_worker,
                            &mut |event| {
                                events.push(event);
                            },
                        );
                        profiler.end(DecodeProfileStage::UnitProcess);
                        if let Err(error) = result {
                            decode_error = Some(error);
                        }
                    }
                })
                .map_err(StreamingDecodeError::Stream)?;
            consumed += step_consumed;
            if let Some(error) = decode_error {
                return Err(error);
            }
            if self.events.slots[0].is_some() || self.state.pending_layout().is_some() {
                break;
            }
        }
        let status = if let Some(event) = self.events.pop() {
            DecodeStatus::Event(event)
        } else if let Some(layout) = self.state.pending_layout() {
            DecodeStatus::NeedFrame(layout)
        } else {
            DecodeStatus::NeedInput
        };
        Ok(DecodeProgress { consumed, status })
    }

    /// Releases a complete frame I-picture at a container-confirmed picture end.
    ///
    /// The caller must supply the complete final slice and drain `step` events
    /// first. Only temporal reference zero is eligible: no earlier picture in
    /// its GOP can follow it in coded order (H.262 6.3.9, 7.12). Field pictures,
    /// P/B pictures, incomplete prefixes, and pending events return `false`.
    /// References and elementary-stream offsets remain valid for later input.
    ///
    /// # Errors
    /// Returns a permanent slice or coverage error for an invalid boundary.
    pub fn release_intra_picture(
        &mut self,
        mut emit: impl FnMut(VideoEvent<Store::SharedFrame>),
    ) -> Result<bool, StreamingDecodeError<Store::Error>> {
        if self.events.slots[0].is_some() {
            return Ok(false);
        }
        if matches!(self.state.assembly, FrameAssembly::Idle) {
            let released = self.state.anchors.release_intra(&mut emit);
            if released {
                self.state.header.close_frame_boundary();
            }
            return Ok(released);
        }
        let FrameAssembly::Decoding(active) = &self.state.assembly else {
            return Ok(false);
        };
        if active.picture.coding_type != crate::PictureCodingType::I
            || active.picture.temporal_reference != 0
            || active.coding.picture_structure != PictureStructure::Frame
        {
            return Ok(false);
        }
        let Some(assembler) = self.assembler.as_mut().filter(|a| a.holds_slice()) else {
            return Ok(false);
        };
        let position = assembler.position();
        let mut result = Ok(());
        assembler.finish_unit(|unit| {
            result = self.state.process_unit(
                unit,
                None,
                &mut self.profiler,
                &mut self.quantizer,
                &mut self.idct,
                &mut self.motion_kernel,
                &mut self.parallel_worker,
                &mut emit,
            );
        })?;
        result?;
        self.state.complete_picture(
            StreamPosition::byte(position),
            &mut self.profiler,
            &mut self.parallel_worker,
            &mut emit,
        )?;
        self.state.header.close_frame_boundary();
        Ok(self.state.anchors.release_intra(&mut emit))
    }

    /// Advances clean-EOF processing by at most one event.
    ///
    /// # Errors
    ///
    /// Returns a permanent stream, allocation, slice, reconstruction, or
    /// coverage error. The decoder must not be reused after an error.
    pub fn finish_step(
        &mut self,
    ) -> Result<FinishProgress<Store::SharedFrame>, StreamingDecodeError<Store::Error>> {
        if let Some(event) = self.events.pop() {
            return Ok(FinishProgress::Event(event));
        }
        if let Some(layout) = self.state.retry_pending_allocation()? {
            return Ok(FinishProgress::NeedFrame(layout));
        }
        if self.eof_processed {
            return Ok(FinishProgress::Finished);
        }

        let Some(assembler) = self.assembler.take() else {
            self.eof_processed = true;
            return Ok(FinishProgress::Finished);
        };
        let position = assembler.position();
        self.finished_position = position;
        let state = &mut self.state;
        let events = &mut self.events;
        let profiler = &mut self.profiler;
        let idct = &mut self.idct;
        let quantizer = &mut self.quantizer;
        let motion_kernel = &mut self.motion_kernel;
        let parallel_worker = &mut self.parallel_worker;
        let mut decode_error = None;
        assembler
            .finish(|unit| {
                if decode_error.is_none()
                    && let Err(error) = state.process_unit(
                        unit,
                        None,
                        profiler,
                        quantizer,
                        idct,
                        motion_kernel,
                        parallel_worker,
                        &mut |event| {
                            events.push(event);
                        },
                    )
                {
                    decode_error = Some(error);
                }
            })
            .map_err(StreamingDecodeError::Stream)?;
        if let Some(error) = decode_error {
            return Err(error);
        }
        self.state.header.finish(position)?;
        if !self.state.header.ended() {
            if self.state.picture_is_active() {
                self.state.complete_picture(
                    StreamPosition::byte(position),
                    profiler,
                    &mut self.parallel_worker,
                    &mut |event| {
                        self.events.push(event);
                    },
                )?;
            }
            self.state.anchors.end(
                StreamPosition::byte(position),
                StreamEndReason::CleanEof,
                &mut |event| self.events.push(event),
            );
        }
        self.eof_processed = true;
        Ok(self
            .events
            .pop()
            .map_or(FinishProgress::Finished, FinishProgress::Event))
    }
}

/// Fixed spill for the few transitions that normatively emit adjacent events
/// at one start-code boundary (delayed anchor, format, and stream end).
struct EventSpill<Frame> {
    slots: [Option<VideoEvent<Frame>>; 4],
}

impl<Frame> EventSpill<Frame> {
    const fn new() -> Self {
        Self {
            slots: [None, None, None, None],
        }
    }

    fn push(&mut self, event: VideoEvent<Frame>) {
        let slot = self
            .slots
            .iter_mut()
            .find(|slot| slot.is_none())
            .expect("one syntax boundary emits at most four decoder events");
        *slot = Some(event);
    }

    fn pop(&mut self) -> Option<VideoEvent<Frame>> {
        let event = self.slots[0].take()?;
        self.slots.rotate_left(1);
        self.slots[3] = None;
        Some(event)
    }
}

struct DecoderState<Store>
where
    Store: FrameStore,
{
    limits: DecodeLimits,
    frame_store: Store,
    header: HeaderState,
    pending_format: Option<PendingFormat>,
    assembly: FrameAssembly<Store::WritableFrame>,
    anchors: AnchorReorder<Store::SharedFrame>,
}

impl<Store> DecoderState<Store>
where
    Store: FrameStore,
{
    const fn new(limits: DecodeLimits, frame_store: Store) -> Self {
        Self {
            limits,
            frame_store,
            header: HeaderState::new(limits),
            pending_format: None,
            assembly: FrameAssembly::Idle,
            anchors: AnchorReorder::new(),
        }
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn process_unit<
        Profiler: DecodeProfiler,
        Quantizer: InverseQuantizationKernel,
        Idct: InverseDctKernel,
        MotionKernel: MotionCompensationKernel,
    >(
        &mut self,
        unit: StartCodeUnit<'_>,
        boundary: Option<StartCode>,
        profiler: &mut Profiler,
        quantizer: &mut Quantizer,
        idct: &mut Idct,
        motion_kernel: &mut MotionKernel,
        parallel_worker: &mut Option<Box<dyn ParallelSliceWorker<Store::SharedFrame>>>,
        emit: &mut impl FnMut(VideoEvent<Store::SharedFrame>),
    ) -> Result<(), StreamingDecodeError<Store::Error>> {
        if unit.start_code.code == 0x00
            && !matches!(self.assembly, FrameAssembly::AwaitingSecondField(_))
        {
            profiler.picture_started();
        }
        profiler.begin(DecodeProfileStage::HeaderProcess);
        let event = self.header.process_unit(unit);
        profiler.end(DecodeProfileStage::HeaderProcess);
        let event = event?;
        if !matches!(
            event,
            HeaderTraceEvent::SequenceExtension { .. }
                | HeaderTraceEvent::SequenceDisplayExtension(_)
                | HeaderTraceEvent::UserData { .. }
        ) {
            self.activate_pending_format(emit);
        }
        match event {
            HeaderTraceEvent::SequenceExtension { parameters, .. } => {
                let layout = FrameLayout::for_sequence(parameters, self.limits)?;
                self.pending_format = Some(PendingFormat {
                    format: VideoFormat::for_sequence(parameters, layout, None),
                    low_delay: parameters.low_delay,
                });
            }
            HeaderTraceEvent::SequenceDisplayExtension(extension) => {
                self.pending_format
                    .as_mut()
                    .expect("display extension follows a validated sequence extension")
                    .format
                    .sequence_display = Some(extension.display);
            }
            HeaderTraceEvent::PictureCodingExtension {
                picture,
                coding,
                parameters,
            } => {
                profiler.begin(DecodeProfileStage::PictureWork);
                let result = self.begin_picture(picture, coding, parameters);
                profiler.end(DecodeProfileStage::PictureWork);
                result?;
            }
            HeaderTraceEvent::QuantMatrixExtension {
                intra_quantizer_matrix,
                non_intra_quantizer_matrix,
                ..
            } => {
                if matches!(self.assembly, FrameAssembly::Skipping) {
                    return Ok(());
                }
                if let Some(matrix) = intra_quantizer_matrix {
                    self.decoding_picture_mut().intra_quantizer_matrix = matrix;
                }
                if let Some(matrix) = non_intra_quantizer_matrix {
                    self.decoding_picture_mut().non_intra_quantizer_matrix = matrix;
                }
            }
            HeaderTraceEvent::Slice(slice) => {
                if !matches!(self.assembly, FrameAssembly::Skipping) {
                    profiler.begin(DecodeProfileStage::PictureWork);
                    let result = self.decode_slice(
                        unit,
                        slice,
                        profiler,
                        quantizer,
                        idct,
                        motion_kernel,
                        parallel_worker,
                    );
                    profiler.end(DecodeProfileStage::PictureWork);
                    result?;
                }
                if let Some(next_start_code) = boundary
                    && !(0x01..=0xaf).contains(&next_start_code.code)
                {
                    if matches!(self.assembly, FrameAssembly::Skipping) {
                        self.assembly = FrameAssembly::Idle;
                    } else {
                        self.complete_picture(
                            StreamPosition::byte(next_start_code.prefix_offset),
                            profiler,
                            parallel_worker,
                            emit,
                        )?;
                    }
                }
            }
            HeaderTraceEvent::SequenceEnd(start_code) => self.anchors.end(
                StreamPosition::byte(start_code.prefix_offset),
                StreamEndReason::SequenceEndCode,
                emit,
            ),
            HeaderTraceEvent::Group(group) => self.anchors.group(group),
            HeaderTraceEvent::SequenceHeader(_)
            | HeaderTraceEvent::Picture(_)
            | HeaderTraceEvent::PictureDisplayExtension(_)
            | HeaderTraceEvent::CopyrightExtension(_)
            | HeaderTraceEvent::OpaquePictureExtension { .. }
            | HeaderTraceEvent::UserData { .. } => {}
        }
        Ok(())
    }

    fn activate_pending_format(&mut self, emit: &mut impl FnMut(VideoEvent<Store::SharedFrame>)) {
        if let Some(pending) = self.pending_format.take() {
            self.anchors
                .sequence(pending.format, pending.low_delay, emit);
        }
    }

    fn begin_picture(
        &mut self,
        picture: PictureHeader,
        coding: PictureCodingExtension,
        sequence: SequenceParameters,
    ) -> Result<(), StreamingDecodeError<Store::Error>> {
        let reference_position =
            StreamPosition::from_relative_bits(picture.position.byte_offset, 10);
        if picture.coding_type == crate::PictureCodingType::B && self.anchors.dual_prime_blocks_b()
        {
            return Err(StreamingDecodeError::Stream(
                MalformedError {
                    position: reference_position,
                    context: SyntaxContext::PictureSubset,
                    kind: MalformedKind::ForbiddenValue {
                        field: crate::SyntaxField::PictureCodingType,
                        value: 3,
                    },
                }
                .into(),
            ));
        }
        let layout = FrameLayout::for_sequence(sequence, self.limits)?;
        let previous = core::mem::replace(&mut self.assembly, FrameAssembly::Idle);
        match previous {
            FrameAssembly::AwaitingSecondField(assembler) => {
                debug_assert_ne!(coding.picture_structure, PictureStructure::Frame);
                debug_assert_eq!(assembler.layout, layout);
                self.assembly = FrameAssembly::Decoding(
                    PendingPicture {
                        sequence,
                        picture,
                        coding,
                        layout,
                    }
                    .begin(
                        assembler.frame,
                        PictureAssemblyRole::SecondField(assembler.first_field),
                        assembler.used_dual_prime,
                    ),
                );
            }
            FrameAssembly::Idle => {
                if picture.coding_type == crate::PictureCodingType::B
                    && self.anchors.skip_unavailable_leading_b()
                {
                    self.assembly = FrameAssembly::Skipping;
                    return Ok(());
                }
                if coding.picture_structure == PictureStructure::Frame {
                    match picture.coding_type {
                        crate::PictureCodingType::I => {}
                        crate::PictureCodingType::P => {
                            self.anchors
                                .p_reference()
                                .map_err(|error| reference_error(error, reference_position))?;
                        }
                        crate::PictureCodingType::B => {
                            self.anchors
                                .b_references()
                                .map_err(|error| reference_error(error, reference_position))?;
                        }
                    }
                } else if picture.coding_type == crate::PictureCodingType::B {
                    self.anchors
                        .b_references()
                        .map_err(|error| reference_error(error, reference_position))?;
                }
                self.assembly = FrameAssembly::PendingAllocation(PendingPicture {
                    sequence,
                    picture,
                    coding,
                    layout,
                });
                let _ = self.retry_pending_allocation()?;
            }
            FrameAssembly::PendingAllocation(_)
            | FrameAssembly::Decoding(_)
            | FrameAssembly::Skipping => {
                unreachable!("header state completes one picture before beginning another")
            }
        }
        Ok(())
    }

    fn retry_pending_allocation(
        &mut self,
    ) -> Result<Option<FrameLayout>, StreamingDecodeError<Store::Error>> {
        let previous = core::mem::replace(&mut self.assembly, FrameAssembly::Idle);
        let FrameAssembly::PendingAllocation(pending) = previous else {
            self.assembly = previous;
            return Ok(None);
        };
        match self.frame_store.try_allocate(pending.layout) {
            Ok(FrameAllocation::Ready(frame)) => {
                let role = if pending.coding.picture_structure == PictureStructure::Frame {
                    PictureAssemblyRole::Frame
                } else {
                    PictureAssemblyRole::FirstField
                };
                self.assembly = FrameAssembly::Decoding(pending.begin(frame, role, false));
                Ok(None)
            }
            Ok(FrameAllocation::TemporarilyUnavailable) => {
                let layout = pending.layout;
                self.assembly = FrameAssembly::PendingAllocation(pending);
                Ok(Some(layout))
            }
            Err(error) => Err(StreamingDecodeError::Allocation {
                position: pending.coding.position,
                error,
            }),
        }
    }

    const fn pending_layout(&self) -> Option<FrameLayout> {
        match &self.assembly {
            FrameAssembly::PendingAllocation(pending) => Some(pending.layout),
            FrameAssembly::Idle
            | FrameAssembly::Decoding(_)
            | FrameAssembly::AwaitingSecondField(_)
            | FrameAssembly::Skipping => None,
        }
    }

    const fn picture_is_active(&self) -> bool {
        matches!(&self.assembly, FrameAssembly::Decoding(_))
    }

    fn decoding_picture_mut(&mut self) -> &mut ActivePicture<Store::WritableFrame> {
        let FrameAssembly::Decoding(active) = &mut self.assembly else {
            panic!("picture syntax requires an active writable frame")
        };
        active
    }

    fn finish_parallel_row(
        active: &mut ActivePicture<Store::WritableFrame>,
        worker: &mut dyn ParallelSliceWorker<Store::SharedFrame>,
    ) -> Result<u16, StreamingDecodeError<Store::Error>> {
        let row = active
            .pending_parallel_row
            .take()
            .expect("a parallel slice row is pending");
        let result = worker
            .finish(active.frame.as_mut(), active.layout, row)
            .map_err(parallel_slice_error)?;
        active.used_dual_prime |= result.used_dual_prime;
        Ok(result.last_macroblock_address)
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    #[cfg_attr(target_os = "espidf", allow(unsafe_code))]
    #[cfg_attr(target_os = "espidf", unsafe(link_section = ".iram1"))]
    fn decode_slice<
        Profiler: DecodeProfiler,
        Quantizer: InverseQuantizationKernel,
        Idct: InverseDctKernel,
        MotionKernel: MotionCompensationKernel,
    >(
        &mut self,
        unit: StartCodeUnit<'_>,
        slice: crate::SliceHeader,
        profiler: &mut Profiler,
        quantizer: &mut Quantizer,
        idct: &mut Idct,
        motion_kernel: &mut MotionKernel,
        parallel_worker: &mut Option<Box<dyn ParallelSliceWorker<Store::SharedFrame>>>,
    ) -> Result<(), StreamingDecodeError<Store::Error>> {
        let (assembly, anchors) = (&mut self.assembly, &self.anchors);
        let FrameAssembly::Decoding(active) = assembly else {
            unreachable!("header state emits slices only after picture coding")
        };
        let prepared = match active.picture.coding_type {
            crate::PictureCodingType::I => {
                let start = parse_intra_slice_start_for_picture(
                    unit,
                    slice,
                    active.sequence,
                    active.coding.picture_structure,
                    active.coding.picture_structure == PictureStructure::Frame
                        && !active.coding.flags.frame_pred_frame_dct(),
                )?;
                PreparedSlice::Intra(start)
            }
            crate::PictureCodingType::P | crate::PictureCodingType::B => PreparedSlice::Predicted(
                if active.coding.picture_structure == PictureStructure::Frame {
                    parse_predicted_slice_start(unit, slice, active.layout)?
                } else {
                    parse_field_predicted_slice_start(unit, slice, active.layout)?
                },
            ),
        };
        let (first_position, first_address) = prepared.position_and_address();
        if active.pending_parallel_row.is_some() && first_address != active.next_uncovered_address {
            let Some(worker) = parallel_worker.as_deref_mut() else {
                unreachable!("a pending row has a worker")
            };
            let last = Self::finish_parallel_row(active, worker)?;
            active.next_uncovered_address = last.saturating_add(1);
        }
        if first_address < active.next_uncovered_address {
            return Err(coverage_error(
                first_position,
                MalformedKind::OverlappingSlice {
                    first_address,
                    next_uncovered_address: active.next_uncovered_address,
                },
            ));
        }
        if first_address > active.next_uncovered_address {
            return Err(coverage_error(
                first_position,
                MalformedKind::MissingMacroblocks {
                    first_address: active.next_uncovered_address,
                    count: first_address - active.next_uncovered_address,
                },
            ));
        }

        profiler.begin(DecodeProfileStage::MatrixPreparation);
        quantizer.prepare_matrices(
            &active.intra_quantizer_matrix,
            &active.non_intra_quantizer_matrix,
        );
        profiler.end(DecodeProfileStage::MatrixPreparation);

        profiler.slice_payload(unit.payload);
        profiler.slice_row(slice.macroblock_row);

        let width = active.layout.coded_width / 16;
        let row_start = slice.macroblock_row * width;
        let worker_row = if let Some(pattern) = parallel_worker
            .as_deref()
            .and_then(|worker| worker.row_pattern())
            .filter(|pattern| !pattern.is_empty())
        {
            pattern[usize::from(slice.macroblock_row) % pattern.len()]
        } else {
            match active.picture.coding_type {
                crate::PictureCodingType::I => {
                    matches!(slice.macroblock_row % 5, 0 | 2)
                }
                crate::PictureCodingType::P => {
                    matches!(slice.macroblock_row % 5, 0 | 2)
                }
                crate::PictureCodingType::B => slice.macroblock_row.is_multiple_of(2),
            }
        };
        if active.coding.picture_structure == PictureStructure::Frame
            && worker_row
            && first_address == row_start
            && active.pending_parallel_row.is_none()
            && let Some(worker) = parallel_worker.as_deref_mut()
        {
            let references = match active.picture.coding_type {
                crate::PictureCodingType::I => ParallelSliceReferences::Intra,
                crate::PictureCodingType::P => ParallelSliceReferences::Forward(
                    anchors
                        .p_reference()
                        .expect("P frame picture began with a reference")
                        .clone(),
                ),
                crate::PictureCodingType::B => {
                    let references = anchors
                        .b_references()
                        .expect("B picture began with a future anchor");
                    ParallelSliceReferences::Bidirectional {
                        past: references.past.cloned(),
                        future: references.future.clone(),
                    }
                }
            };
            worker
                .submit(
                    ParallelSliceJob {
                        start_code: unit.start_code,
                        slice,
                        layout: active.layout,
                        sequence: active.sequence,
                        coding: active.coding,
                        intra_matrix: active.intra_quantizer_matrix,
                        non_intra_matrix: active.non_intra_quantizer_matrix,
                        scale_type: active.quantizer_scale_type,
                        options: active.block_coding_options,
                        references,
                    },
                    unit.payload,
                )
                .map_err(parallel_slice_error)?;
            active.next_uncovered_address = row_start + width;
            active.pending_parallel_row = Some(slice.macroblock_row);
            active.slice_count = active.slice_count.saturating_add(1);
            return Ok(());
        }

        let last_address = match active.picture.coding_type {
            crate::PictureCodingType::I => {
                let concealment_f_code =
                    active.coding.flags.concealment_motion_vectors().then(|| {
                        FrameMotionFCode::new(
                            active.coding.f_code[0][0],
                            active.coding.f_code[0][1],
                        )
                        .expect("validated concealment motion f_code values are usable")
                    });
                let PreparedSlice::Intra(start) = prepared else {
                    unreachable!("I picture has prepared I slice state")
                };
                profiler.begin(DecodeProfileStage::IntraSliceDecode);
                let decoded = decode_prepared_intra_slice_profiled(
                    unit,
                    start,
                    active.layout,
                    &active.intra_quantizer_matrix,
                    active.quantizer_scale_type,
                    active.block_coding_options,
                    active.coding.picture_structure == PictureStructure::Frame
                        && !active.coding.flags.frame_pred_frame_dct(),
                    active.coding.picture_structure,
                    concealment_f_code,
                    active.frame.as_mut(),
                    profiler,
                    quantizer,
                    idct,
                );
                profiler.end(DecodeProfileStage::IntraSliceDecode);
                decoded?.last_macroblock_address
            }
            crate::PictureCodingType::P => {
                let PreparedSlice::Predicted(start) = prepared else {
                    unreachable!("P picture has prepared P slice state")
                };
                profiler.begin(DecodeProfileStage::PredictedSliceDecode);
                let decoded = if active.coding.picture_structure == PictureStructure::Frame {
                    let reference = anchors
                        .p_reference()
                        .expect("P frame picture began with a reference");
                    decode_prepared_progressive_p_slice_profiled(
                        unit,
                        slice,
                        start,
                        PredictedSliceContext {
                            layout: active.layout,
                            intra_matrix: &active.intra_quantizer_matrix,
                            non_intra_matrix: &active.non_intra_quantizer_matrix,
                            scale_type: active.quantizer_scale_type,
                            options: active.block_coding_options,
                            coding: active.coding,
                        },
                        active.frame.as_mut(),
                        reference.as_ref(),
                        profiler,
                        quantizer,
                        idct,
                        motion_kernel,
                    )
                } else {
                    let previous = anchors.optional_p_reference().map(AsRef::as_ref);
                    let current_first = active
                        .role
                        .first_field()
                        .and_then(|first| first.coding.picture_structure.field_parity());
                    let intra_first_pair = active.role.first_field().is_some_and(|first| {
                        first.header.coding_type == crate::PictureCodingType::I
                    });
                    decode_prepared_p_field_slice(
                        unit,
                        slice,
                        start,
                        FieldPredictedSliceContext {
                            layout: active.layout,
                            intra_matrix: &active.intra_quantizer_matrix,
                            non_intra_matrix: &active.non_intra_quantizer_matrix,
                            scale_type: active.quantizer_scale_type,
                            options: active.block_coding_options,
                            coding: active.coding,
                        },
                        active.frame.as_mut(),
                        PFieldReferences {
                            previous,
                            current_first,
                            intra_first_pair,
                        },
                        profiler,
                        quantizer,
                        idct,
                        motion_kernel,
                    )
                };
                profiler.end(DecodeProfileStage::PredictedSliceDecode);
                let decoded = decoded?;
                active.used_dual_prime |= decoded.dual_prime_macroblock_count != 0;
                decoded.last_macroblock_address
            }
            crate::PictureCodingType::B => {
                let references = anchors
                    .b_references()
                    .expect("B picture began with a future anchor");
                let PreparedSlice::Predicted(start) = prepared else {
                    unreachable!("B picture has prepared predicted slice state")
                };
                let references = BidirectionalReferences {
                    forward: references.past.map(AsRef::as_ref),
                    backward: references.future.as_ref(),
                };
                profiler.begin(DecodeProfileStage::PredictedSliceDecode);
                let decoded = if active.coding.picture_structure == PictureStructure::Frame {
                    decode_prepared_progressive_b_slice_profiled(
                        unit,
                        slice,
                        start,
                        BidirectionalSliceContext {
                            layout: active.layout,
                            intra_matrix: &active.intra_quantizer_matrix,
                            non_intra_matrix: &active.non_intra_quantizer_matrix,
                            scale_type: active.quantizer_scale_type,
                            options: active.block_coding_options,
                            coding: active.coding,
                        },
                        active.frame.as_mut(),
                        references,
                        profiler,
                        quantizer,
                        idct,
                        motion_kernel,
                    )
                } else {
                    decode_prepared_b_field_slice(
                        unit,
                        slice,
                        start,
                        FieldPredictedSliceContext {
                            layout: active.layout,
                            intra_matrix: &active.intra_quantizer_matrix,
                            non_intra_matrix: &active.non_intra_quantizer_matrix,
                            scale_type: active.quantizer_scale_type,
                            options: active.block_coding_options,
                            coding: active.coding,
                        },
                        active.frame.as_mut(),
                        references,
                        profiler,
                        quantizer,
                        idct,
                        motion_kernel,
                    )
                };
                profiler.end(DecodeProfileStage::PredictedSliceDecode);
                let decoded = decoded?;
                active.used_dual_prime |= decoded.dual_prime_macroblock_count != 0;
                decoded.last_macroblock_address
            }
        };
        active.next_uncovered_address = last_address.saturating_add(1);
        active.slice_count = active.slice_count.saturating_add(1);
        if let Some(row) = active.pending_parallel_row {
            let Some(worker) = parallel_worker.as_deref_mut() else {
                unreachable!("a pending row has a worker")
            };
            let last = Self::finish_parallel_row(active, worker)?;
            let expected = row.saturating_add(1) * width;
            if last.saturating_add(1) != expected {
                return Err(coverage_error(
                    first_position,
                    MalformedKind::MissingMacroblocks {
                        first_address: last.saturating_add(1),
                        count: expected.saturating_sub(last.saturating_add(1)),
                    },
                ));
            }
        }
        Ok(())
    }

    fn complete_picture<Profiler: DecodeProfiler>(
        &mut self,
        boundary: StreamPosition,
        profiler: &mut Profiler,
        parallel_worker: &mut Option<Box<dyn ParallelSliceWorker<Store::SharedFrame>>>,
        emit: &mut impl FnMut(VideoEvent<Store::SharedFrame>),
    ) -> Result<(), StreamingDecodeError<Store::Error>> {
        let previous = core::mem::replace(&mut self.assembly, FrameAssembly::Idle);
        let FrameAssembly::Decoding(mut active) = previous else {
            unreachable!("a decoded slice belongs to an active picture")
        };
        if active.pending_parallel_row.is_some() {
            let Some(worker) = parallel_worker.as_deref_mut() else {
                unreachable!("a pending row has a worker")
            };
            let last = Self::finish_parallel_row(&mut active, worker)?;
            active.next_uncovered_address = last.saturating_add(1);
        }
        let macroblock_count = (active.layout.coded_width / 16)
            * match active.coding.picture_structure {
                PictureStructure::Frame => active.layout.coded_height / 16,
                PictureStructure::TopField | PictureStructure::BottomField => {
                    active.layout.coded_height / 32
                }
            };
        if active.next_uncovered_address != macroblock_count {
            return Err(coverage_error(
                boundary,
                MalformedKind::MissingMacroblocks {
                    first_address: active.next_uncovered_address,
                    count: macroblock_count - active.next_uncovered_address,
                },
            ));
        }

        let current = CodedPictureInfo {
            header: active.picture,
            coding: active.coding,
            slice_count: active.slice_count,
            source_range: CodedPictureRange {
                start: active.picture.position.byte_offset.saturating_sub(4),
                end: boundary.byte_offset,
            },
        };
        if matches!(active.role, PictureAssemblyRole::FirstField) {
            self.assembly = FrameAssembly::AwaitingSecondField(FrameAssembler {
                layout: active.layout,
                frame: active.frame,
                first_field: current,
                used_dual_prime: active.used_dual_prime,
            });
            return Ok(());
        }

        let (syntax, presentation) = match active.role {
            PictureAssemblyRole::SecondField(first) => (
                CodedFrameSyntax::fields(first, current)
                    .expect("header state validated field-pair structure and coding types"),
                field_pair_presentation(active.sequence, first.coding.picture_structure),
            ),
            PictureAssemblyRole::Frame => (
                CodedFrameSyntax::frame(current)
                    .expect("frame-picture completion retains frame structure"),
                active.presentation,
            ),
            PictureAssemblyRole::FirstField => {
                unreachable!("first-field completion returns before frame publication")
            }
        };
        let candidate = DecodedFrame {
            syntax,
            layout: active.layout,
            frame: active.frame,
            presentation,
        };
        let position = StreamPosition::from_relative_bits(
            candidate.syntax.first_picture().header.position.byte_offset,
            10,
        );
        self.anchors
            .preflight_complete_frame(&candidate)
            .map_err(|error| reference_error(error, position))?;
        profiler.frame_completed(&candidate.syntax, candidate.presentation);
        let DecodedFrame {
            syntax,
            layout,
            frame,
            presentation,
        } = candidate;
        let frame = self.frame_store.freeze(frame);
        self.anchors.complete_frame(
            DecodedFrame {
                syntax,
                layout,
                frame,
                presentation,
            },
            active.used_dual_prime,
            emit,
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
struct PendingFormat {
    format: VideoFormat,
    low_delay: bool,
}

#[derive(Debug)]
// These states deliberately own their in-progress buffers: codec crates are
// `no_std`, and frame allocation policy belongs exclusively to `FrameStore`.
#[allow(clippy::large_enum_variant)]
enum FrameAssembly<Frame> {
    Idle,
    PendingAllocation(PendingPicture),
    Decoding(ActivePicture<Frame>),
    AwaitingSecondField(FrameAssembler<Frame>),
    Skipping,
}

#[derive(Clone, Copy, Debug)]
struct PendingPicture {
    sequence: SequenceParameters,
    picture: PictureHeader,
    coding: PictureCodingExtension,
    layout: FrameLayout,
}

impl PendingPicture {
    fn begin<Frame>(
        self,
        frame: Frame,
        role: PictureAssemblyRole,
        used_dual_prime: bool,
    ) -> ActivePicture<Frame> {
        ActivePicture {
            sequence: self.sequence,
            picture: self.picture,
            coding: self.coding,
            layout: self.layout,
            intra_quantizer_matrix: self.sequence.intra_quantizer_matrix,
            non_intra_quantizer_matrix: self.sequence.non_intra_quantizer_matrix,
            quantizer_scale_type: if self.coding.flags.q_scale_type() {
                QuantizerScaleType::NonLinear
            } else {
                QuantizerScaleType::Linear
            },
            block_coding_options: PictureBlockCodingOptions::for_picture(self.coding),
            frame,
            next_uncovered_address: 0,
            pending_parallel_row: None,
            slice_count: 0,
            presentation: frame_presentation(self.sequence, self.coding),
            role,
            used_dual_prime,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum PictureAssemblyRole {
    Frame,
    FirstField,
    SecondField(CodedPictureInfo),
}

impl PictureAssemblyRole {
    const fn first_field(self) -> Option<CodedPictureInfo> {
        match self {
            Self::SecondField(first) => Some(first),
            Self::Frame | Self::FirstField => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum PreparedSlice {
    Intra(crate::IntraSliceStart),
    Predicted(PredictedSliceStart),
}

impl PreparedSlice {
    const fn position_and_address(self) -> (StreamPosition, u16) {
        match self {
            Self::Intra(start) => (start.macroblock.position, start.macroblock.address),
            Self::Predicted(start) => (start.position, start.address),
        }
    }
}

#[derive(Debug)]
struct ActivePicture<Frame> {
    sequence: SequenceParameters,
    picture: PictureHeader,
    coding: PictureCodingExtension,
    layout: FrameLayout,
    intra_quantizer_matrix: IntraQuantizerMatrix,
    non_intra_quantizer_matrix: crate::NonIntraQuantizerMatrix,
    quantizer_scale_type: QuantizerScaleType,
    block_coding_options: PictureBlockCodingOptions,
    frame: Frame,
    next_uncovered_address: u16,
    pending_parallel_row: Option<u16>,
    slice_count: u16,
    presentation: PresentationInfo,
    role: PictureAssemblyRole,
    used_dual_prime: bool,
}

/// Private half-complete coded frame. The writable lease is retained rather
/// than frozen or copied between its two coded fields.
#[derive(Debug)]
struct FrameAssembler<Frame> {
    layout: FrameLayout,
    frame: Frame,
    first_field: CodedPictureInfo,
    used_dual_prime: bool,
}

fn coverage_error<AllocationError>(
    position: StreamPosition,
    kind: MalformedKind,
) -> StreamingDecodeError<AllocationError> {
    StreamingDecodeError::Stream(
        MalformedError {
            position,
            context: SyntaxContext::PictureData,
            kind,
        }
        .into(),
    )
}

fn parallel_slice_error<AllocationError>(
    error: ParallelSliceError,
) -> StreamingDecodeError<AllocationError> {
    match error {
        ParallelSliceError::Intra(error) => StreamingDecodeError::IntraSlice(error),
        ParallelSliceError::Predicted(error) => StreamingDecodeError::PredictedSlice(error),
        ParallelSliceError::Unavailable => {
            StreamingDecodeError::ParallelSliceWorker(ParallelSliceError::Unavailable)
        }
    }
}

fn reference_error<AllocationError>(
    _error: ReferenceError,
    position: StreamPosition,
) -> StreamingDecodeError<AllocationError> {
    StreamingDecodeError::ReferenceUnavailable { position }
}
