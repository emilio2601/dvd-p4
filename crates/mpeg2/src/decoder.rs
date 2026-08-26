//! Streaming reconstruction of progressive Main Profile I-pictures from
//! ITU-T H.262 (02/2000), clauses 6.1.1.4, 6.1.2, 6.1.2.2, 6.2.3.7,
//! 6.2.3.2, 6.2.4 through 6.2.6, 6.3.11, 6.3.16 through 6.3.18,
//! 7.1 through 7.4, and Table 8-5.

use crate::{
    DecodeError, DecodeLimits, FrameAllocator, FrameLayout, HeaderTraceEvent, IntraQuantizerMatrix,
    IntraSliceDecodeError, MalformedError, MalformedKind, PictureCodingExtension, PictureHeader,
    QuantizerScaleType, SequenceParameters, StartCode, StartCodeUnit, StartCodeUnitAssembler,
    StreamPosition, SyntaxContext, decode_intra_slice_with_quantization, parse_intra_slice_start,
    stream::HeaderState,
};

/// Failure while incrementally reconstructing supported pictures.
#[derive(Debug)]
pub enum StreamingDecodeError<AllocationError> {
    /// Invalid, incomplete, limited, or unsupported elementary-stream syntax.
    Stream(DecodeError),
    /// The caller's frame allocator rejected a checked layout.
    Allocation {
        /// Picture-coding extension whose validated picture required storage.
        position: StreamPosition,
        /// Platform-specific allocation failure.
        error: AllocationError,
    },
    /// Slice coefficient decoding or macroblock reconstruction failed.
    Slice(IntraSliceDecodeError),
}

impl<AllocationError> From<DecodeError> for StreamingDecodeError<AllocationError> {
    fn from(error: DecodeError) -> Self {
        Self::Stream(error)
    }
}

impl<AllocationError> From<IntraSliceDecodeError> for StreamingDecodeError<AllocationError> {
    fn from(error: IntraSliceDecodeError) -> Self {
        Self::Slice(error)
    }
}

/// One complete progressive intra frame borrowed for an emission callback.
#[derive(Clone, Copy, Debug)]
pub struct DecodedIntraPicture<'a> {
    /// Header that introduced the reconstructed picture.
    pub picture: PictureHeader,
    /// Validated coding controls used for reconstruction.
    pub coding: PictureCodingExtension,
    /// Visible and macroblock-rounded frame layout.
    pub layout: FrameLayout,
    /// Complete caller-allocated Y, Cb, and Cr storage.
    pub frame: &'a [u8],
    /// Number of slices contributing to this picture.
    pub slice_count: u16,
}

/// Bounded incremental decoder for the supported progressive I-picture subset.
///
/// Input is assembled into bounded start-code units. Full frames are obtained
/// through the caller's [`FrameAllocator`] and remain owned by the decoder until
/// a non-slice start code terminates the current picture. The completed frame is
/// borrowed only for the duration of the emission callback.
///
/// A decoder must not be reused after any returned error.
pub struct Mpeg2Decoder<Allocator>
where
    Allocator: FrameAllocator,
{
    assembler: StartCodeUnitAssembler,
    state: DecoderState<Allocator>,
}

impl<Allocator> Mpeg2Decoder<Allocator>
where
    Allocator: FrameAllocator,
{
    /// Creates a streaming decoder with explicit bounds and allocation policy.
    #[must_use]
    pub const fn new(limits: DecodeLimits, allocator: Allocator) -> Self {
        Self {
            assembler: StartCodeUnitAssembler::new(limits.max_unit_bytes),
            state: DecoderState::new(limits, allocator),
        }
    }

    /// Absolute offset immediately following all accepted input.
    #[must_use]
    pub const fn position(&self) -> u64 {
        self.assembler.position()
    }

    /// Pushes arbitrary elementary-stream bytes and emits completed pictures.
    ///
    /// A picture is emitted only after all macroblocks have been reconstructed
    /// exactly once and the following non-slice start code has been observed.
    /// Events emitted before a later error remain valid.
    ///
    /// # Errors
    ///
    /// Returns typed stream, allocation, slice, reconstruction, or coverage
    /// errors. The current picture is never emitted after one of these failures.
    pub fn push(
        &mut self,
        bytes: &[u8],
        mut emit: impl FnMut(DecodedIntraPicture<'_>),
    ) -> Result<(), StreamingDecodeError<Allocator::Error>> {
        let state = &mut self.state;
        let mut decode_error = None;
        let assembly_result = self.assembler.push_with_boundary(bytes, |unit, boundary| {
            if decode_error.is_none()
                && let Err(error) = state.process_unit(unit, Some(boundary), &mut emit)
            {
                decode_error = Some(error);
            }
        });
        if let Some(error) = decode_error {
            return Err(error);
        }
        assembly_result.map_err(StreamingDecodeError::Stream)
    }

    /// Finishes a complete elementary stream and processes its final unit.
    ///
    /// # Errors
    ///
    /// Returns a typed error for truncated syntax, a missing sequence end,
    /// incomplete picture coverage, allocation failure, or slice failure.
    pub fn finish(
        self,
        mut emit: impl FnMut(DecodedIntraPicture<'_>),
    ) -> Result<(), StreamingDecodeError<Allocator::Error>> {
        let position = self.assembler.position();
        let mut state = self.state;
        let mut decode_error = None;
        let assembly_result = self.assembler.finish(|unit| {
            if decode_error.is_none()
                && let Err(error) = state.process_unit(unit, None, &mut emit)
            {
                decode_error = Some(error);
            }
        });
        if let Some(error) = decode_error {
            return Err(error);
        }
        assembly_result.map_err(StreamingDecodeError::Stream)?;
        state.header.finish(position)?;
        Ok(())
    }
}

struct DecoderState<Allocator>
where
    Allocator: FrameAllocator,
{
    limits: DecodeLimits,
    allocator: Allocator,
    header: HeaderState,
    sequence: Option<SequenceParameters>,
    pending_picture: Option<PictureHeader>,
    active_picture: Option<ActivePicture<Allocator::Frame>>,
}

impl<Allocator> DecoderState<Allocator>
where
    Allocator: FrameAllocator,
{
    const fn new(limits: DecodeLimits, allocator: Allocator) -> Self {
        Self {
            limits,
            allocator,
            header: HeaderState::new(limits),
            sequence: None,
            pending_picture: None,
            active_picture: None,
        }
    }

    fn process_unit(
        &mut self,
        unit: StartCodeUnit<'_>,
        boundary: Option<StartCode>,
        emit: &mut impl FnMut(DecodedIntraPicture<'_>),
    ) -> Result<(), StreamingDecodeError<Allocator::Error>> {
        let event = self.header.process_unit(unit)?;
        match event {
            HeaderTraceEvent::SequenceHeader(_) => {
                self.sequence = None;
            }
            HeaderTraceEvent::SequenceExtension { parameters, .. } => {
                FrameLayout::for_sequence(parameters, self.limits)?;
                self.sequence = Some(parameters);
            }
            HeaderTraceEvent::Picture(picture) => {
                self.pending_picture = Some(picture);
            }
            HeaderTraceEvent::PictureCodingExtension(coding) => {
                self.begin_picture(coding)?;
            }
            HeaderTraceEvent::QuantMatrixExtension {
                intra_quantizer_matrix,
                ..
            } => {
                if let Some(matrix) = intra_quantizer_matrix {
                    self.sequence
                        .as_mut()
                        .expect("matrix extension requires sequence state")
                        .intra_quantizer_matrix = matrix;
                    self.active_picture
                        .as_mut()
                        .expect("matrix extension follows picture coding")
                        .intra_quantizer_matrix = matrix;
                }
            }
            HeaderTraceEvent::Slice(slice) => {
                self.decode_slice(unit, slice)?;
                if let Some(next_start_code) = boundary
                    && !(0x01..=0xaf).contains(&next_start_code.code)
                {
                    self.complete_picture(next_start_code, emit)?;
                }
            }
            HeaderTraceEvent::Group(_)
            | HeaderTraceEvent::UserData { .. }
            | HeaderTraceEvent::SequenceEnd(_) => {}
        }
        Ok(())
    }

    fn begin_picture(
        &mut self,
        coding: PictureCodingExtension,
    ) -> Result<(), StreamingDecodeError<Allocator::Error>> {
        let sequence = self
            .sequence
            .expect("header state emits picture coding only within a sequence");
        let picture = self
            .pending_picture
            .take()
            .expect("header state emits picture coding only after a picture header");
        let layout = FrameLayout::for_sequence(sequence, self.limits)?;
        let frame =
            self.allocator
                .allocate(layout)
                .map_err(|error| StreamingDecodeError::Allocation {
                    position: coding.position,
                    error,
                })?;
        self.active_picture = Some(ActivePicture {
            picture,
            coding,
            layout,
            intra_quantizer_matrix: sequence.intra_quantizer_matrix,
            quantizer_scale_type: if coding.flags.q_scale_type() {
                QuantizerScaleType::NonLinear
            } else {
                QuantizerScaleType::Linear
            },
            frame,
            next_uncovered_address: 0,
            slice_count: 0,
        });
        Ok(())
    }

    fn decode_slice(
        &mut self,
        unit: StartCodeUnit<'_>,
        slice: crate::SliceHeader,
    ) -> Result<(), StreamingDecodeError<Allocator::Error>> {
        let sequence = self
            .sequence
            .expect("header state emits slices only within a sequence");
        let active = self
            .active_picture
            .as_mut()
            .expect("header state emits slices only after picture coding");
        let start = parse_intra_slice_start(unit, slice, sequence)?;
        let first_address = start.macroblock.address;
        if first_address < active.next_uncovered_address {
            return Err(coverage_error(
                start.macroblock.position,
                MalformedKind::OverlappingSlice {
                    first_address,
                    next_uncovered_address: active.next_uncovered_address,
                },
            ));
        }
        if first_address > active.next_uncovered_address {
            return Err(coverage_error(
                start.macroblock.position,
                MalformedKind::MissingMacroblocks {
                    first_address: active.next_uncovered_address,
                    count: first_address - active.next_uncovered_address,
                },
            ));
        }

        let decoded = decode_intra_slice_with_quantization(
            unit,
            slice,
            active.layout,
            &active.intra_quantizer_matrix,
            active.quantizer_scale_type,
            active.frame.as_mut(),
        )?;
        active.next_uncovered_address = decoded.last_macroblock_address.saturating_add(1);
        active.slice_count = active.slice_count.saturating_add(1);
        Ok(())
    }

    fn complete_picture(
        &mut self,
        boundary: StartCode,
        emit: &mut impl FnMut(DecodedIntraPicture<'_>),
    ) -> Result<(), StreamingDecodeError<Allocator::Error>> {
        let active = self
            .active_picture
            .take()
            .expect("a decoded slice belongs to an active picture");
        let macroblock_count = (active.layout.coded_width / 16) * (active.layout.coded_height / 16);
        if active.next_uncovered_address != macroblock_count {
            return Err(coverage_error(
                StreamPosition::byte(boundary.prefix_offset),
                MalformedKind::MissingMacroblocks {
                    first_address: active.next_uncovered_address,
                    count: macroblock_count - active.next_uncovered_address,
                },
            ));
        }

        emit(DecodedIntraPicture {
            picture: active.picture,
            coding: active.coding,
            layout: active.layout,
            frame: active.frame.as_ref(),
            slice_count: active.slice_count,
        });
        Ok(())
    }
}

#[derive(Debug)]
struct ActivePicture<Frame> {
    picture: PictureHeader,
    coding: PictureCodingExtension,
    layout: FrameLayout,
    intra_quantizer_matrix: IntraQuantizerMatrix,
    quantizer_scale_type: QuantizerScaleType,
    frame: Frame,
    next_uncovered_address: u16,
    slice_count: u16,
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
