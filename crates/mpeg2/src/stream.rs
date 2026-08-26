//! Ordered, incremental MPEG-2 header tracing.

use crate::{
    DecodeError, DecodeLimits, GroupHeader, IncompleteError, MalformedError, MalformedKind,
    PictureCodingExtension, PictureHeader, SequenceExtension, SequenceHeader, SequenceParameters,
    SliceHeader, StartCode, StartCodeUnit, StartCodeUnitAssembler, StreamExpectation,
    StreamPosition, SyntaxContext, UnsupportedError, UnsupportedKind, parse_group_header,
    parse_picture_coding_extension, parse_picture_header, parse_sequence_extension,
    parse_sequence_header, parse_slice_header, validate_group_header, validate_picture_subset,
    validate_sequence_subset,
};

/// One validated event in elementary-stream order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HeaderTraceEvent {
    /// Parsed sequence header, pending its required MPEG-2 extension.
    SequenceHeader(SequenceHeader),
    /// Parsed sequence extension and combined supported-subset parameters.
    SequenceExtension {
        /// Raw sequence-extension fields.
        extension: SequenceExtension,
        /// Validated combined sequence parameters.
        parameters: SequenceParameters,
    },
    /// Parsed group-of-pictures header.
    Group(GroupHeader),
    /// Parsed picture header, pending its required coding extension.
    Picture(PictureHeader),
    /// Parsed and supported picture-coding extension.
    PictureCodingExtension(PictureCodingExtension),
    /// Parsed slice fields through the first macroblock bit.
    Slice(SliceHeader),
    /// Uninterpreted user data retained only for its position and bounded length.
    UserData {
        /// User-data start code.
        start_code: StartCode,
        /// Number of payload bytes.
        payload_len: usize,
    },
    /// Sequence-end code.
    SequenceEnd(StartCode),
}

/// Bounded incremental parser for ordered MPEG-2 header traces.
///
/// Macroblock data inside slice units is not parsed. A parser must not be
/// reused after any error.
#[derive(Debug)]
pub struct Mpeg2HeaderParser {
    assembler: StartCodeUnitAssembler,
    state: HeaderState,
}

impl Mpeg2HeaderParser {
    /// Creates a parser with explicit allocation and dimension limits.
    #[must_use]
    pub const fn new(limits: DecodeLimits) -> Self {
        Self {
            assembler: StartCodeUnitAssembler::new(limits.max_unit_bytes),
            state: HeaderState::new(limits),
        }
    }

    /// Absolute offset immediately following all accepted input.
    #[must_use]
    pub const fn position(&self) -> u64 {
        self.assembler.position()
    }

    /// Pushes arbitrary bytes and emits fully parsed units in stream order.
    ///
    /// # Errors
    ///
    /// Returns typed positional assembly, syntax, ordering, limit, or subset
    /// errors. Events emitted before an error remain valid.
    pub fn push(
        &mut self,
        bytes: &[u8],
        mut emit: impl FnMut(HeaderTraceEvent),
    ) -> Result<(), DecodeError> {
        let state = &mut self.state;
        let mut parse_error = None;
        let assembly_result = self.assembler.push(bytes, |unit| {
            if parse_error.is_none()
                && let Err(error) = state.process_unit(unit, &mut emit)
            {
                parse_error = Some(error);
            }
        });
        if let Some(error) = parse_error {
            return Err(error);
        }
        assembly_result
    }

    /// Finishes a complete elementary stream and emits its final unit.
    ///
    /// # Errors
    ///
    /// Returns a typed positional error for a truncated prefix or header, a
    /// missing required unit, an absent sequence end, or any validation error.
    pub fn finish(self, mut emit: impl FnMut(HeaderTraceEvent)) -> Result<(), DecodeError> {
        let position = self.assembler.position();
        let mut state = self.state;
        let mut parse_error = None;
        let assembly_result = self.assembler.finish(|unit| {
            if parse_error.is_none()
                && let Err(error) = state.process_unit(unit, &mut emit)
            {
                parse_error = Some(error);
            }
        });
        if let Some(error) = parse_error {
            return Err(error);
        }
        assembly_result?;
        state.finish(position)
    }
}

#[derive(Debug)]
struct HeaderState {
    limits: DecodeLimits,
    pending_sequence: Option<SequenceHeader>,
    sequence: Option<SequenceParameters>,
    pending_picture: Option<PictureHeader>,
    picture_coding: bool,
    saw_slice: bool,
    ended: bool,
}

impl HeaderState {
    const fn new(limits: DecodeLimits) -> Self {
        Self {
            limits,
            pending_sequence: None,
            sequence: None,
            pending_picture: None,
            picture_coding: false,
            saw_slice: false,
            ended: false,
        }
    }

    fn process_unit(
        &mut self,
        unit: StartCodeUnit<'_>,
        emit: &mut impl FnMut(HeaderTraceEvent),
    ) -> Result<(), DecodeError> {
        if self.ended {
            return Err(unexpected_unit(unit, StreamExpectation::EndOfStream));
        }
        if self.pending_sequence.is_some() && unit.start_code.code != 0xb5 {
            return Err(self.missing_sequence_extension());
        }
        if self.pending_picture.is_some() && unit.start_code.code != 0xb5 {
            return Err(unexpected_unit(
                unit,
                StreamExpectation::PictureCodingExtension,
            ));
        }

        match unit.start_code.code {
            0x00 => self.process_picture(unit, emit),
            0x01..=0xaf => self.process_slice(unit, emit),
            0xb2 => self.process_user_data(unit, emit),
            0xb3 => self.process_sequence_header(unit, emit),
            0xb5 => self.process_extension(unit, emit),
            0xb7 => self.process_sequence_end(unit, emit),
            0xb8 => self.process_group(unit, emit),
            code => Err(UnsupportedError {
                position: StreamPosition::byte(unit.start_code.prefix_offset),
                context: SyntaxContext::Stream,
                kind: UnsupportedKind::StartCode { code },
            }
            .into()),
        }
    }

    fn process_sequence_header(
        &mut self,
        unit: StartCodeUnit<'_>,
        emit: &mut impl FnMut(HeaderTraceEvent),
    ) -> Result<(), DecodeError> {
        self.require_picture_complete(unit)?;
        let header = parse_sequence_header(unit)?;
        self.pending_sequence = Some(header);
        self.sequence = None;
        self.picture_coding = false;
        self.saw_slice = false;
        emit(HeaderTraceEvent::SequenceHeader(header));
        Ok(())
    }

    fn process_extension(
        &mut self,
        unit: StartCodeUnit<'_>,
        emit: &mut impl FnMut(HeaderTraceEvent),
    ) -> Result<(), DecodeError> {
        if let Some(header) = self.pending_sequence {
            let extension = parse_sequence_extension(unit)?;
            let parameters = validate_sequence_subset(&header, &extension, self.limits)?;
            self.pending_sequence = None;
            self.sequence = Some(parameters);
            emit(HeaderTraceEvent::SequenceExtension {
                extension,
                parameters,
            });
            return Ok(());
        }
        if let Some(picture) = self.pending_picture {
            let coding = parse_picture_coding_extension(unit)?;
            validate_picture_subset(&picture, &coding)?;
            self.pending_picture = None;
            self.picture_coding = true;
            emit(HeaderTraceEvent::PictureCodingExtension(coding));
            return Ok(());
        }

        let identifier = extension_identifier(unit)?;
        Err(UnsupportedError {
            position: StreamPosition::byte(unit.start_code.payload_offset),
            context: SyntaxContext::Stream,
            kind: UnsupportedKind::Extension { identifier },
        }
        .into())
    }

    fn process_group(
        &mut self,
        unit: StartCodeUnit<'_>,
        emit: &mut impl FnMut(HeaderTraceEvent),
    ) -> Result<(), DecodeError> {
        let sequence = self.require_sequence(unit)?;
        self.require_picture_complete(unit)?;
        let group = parse_group_header(unit)?;
        validate_group_header(&group, sequence.frame_rate)?;
        self.picture_coding = false;
        self.saw_slice = false;
        emit(HeaderTraceEvent::Group(group));
        Ok(())
    }

    fn process_picture(
        &mut self,
        unit: StartCodeUnit<'_>,
        emit: &mut impl FnMut(HeaderTraceEvent),
    ) -> Result<(), DecodeError> {
        self.require_sequence(unit)?;
        self.require_picture_complete(unit)?;
        let picture = parse_picture_header(unit)?;
        self.pending_picture = Some(picture);
        self.picture_coding = false;
        self.saw_slice = false;
        emit(HeaderTraceEvent::Picture(picture));
        Ok(())
    }

    fn process_slice(
        &mut self,
        unit: StartCodeUnit<'_>,
        emit: &mut impl FnMut(HeaderTraceEvent),
    ) -> Result<(), DecodeError> {
        let sequence = self.require_sequence(unit)?;
        if !self.picture_coding {
            return Err(unexpected_unit(
                unit,
                StreamExpectation::PictureCodingExtension,
            ));
        }
        let slice = parse_slice_header(unit, sequence.height)?;
        self.saw_slice = true;
        emit(HeaderTraceEvent::Slice(slice));
        Ok(())
    }

    fn process_user_data(
        &self,
        unit: StartCodeUnit<'_>,
        emit: &mut impl FnMut(HeaderTraceEvent),
    ) -> Result<(), DecodeError> {
        self.require_sequence(unit)?;
        emit(HeaderTraceEvent::UserData {
            start_code: unit.start_code,
            payload_len: unit.payload.len(),
        });
        Ok(())
    }

    fn process_sequence_end(
        &mut self,
        unit: StartCodeUnit<'_>,
        emit: &mut impl FnMut(HeaderTraceEvent),
    ) -> Result<(), DecodeError> {
        self.require_sequence(unit)?;
        self.require_picture_complete(unit)?;
        if let Some(index) = unit.payload.iter().position(|byte| *byte != 0) {
            return Err(MalformedError {
                position: StreamPosition::byte(
                    unit.start_code.payload_offset.saturating_add(index as u64),
                ),
                context: SyntaxContext::Stream,
                kind: MalformedKind::NonZeroPadding,
            }
            .into());
        }
        self.ended = true;
        emit(HeaderTraceEvent::SequenceEnd(unit.start_code));
        Ok(())
    }

    fn require_sequence(&self, unit: StartCodeUnit<'_>) -> Result<SequenceParameters, DecodeError> {
        self.sequence
            .ok_or_else(|| unexpected_unit(unit, StreamExpectation::SequenceHeader))
    }

    fn require_picture_complete(&self, unit: StartCodeUnit<'_>) -> Result<(), DecodeError> {
        if self.picture_coding && !self.saw_slice {
            Err(unexpected_unit(unit, StreamExpectation::Slice))
        } else {
            Ok(())
        }
    }

    fn missing_sequence_extension(&self) -> DecodeError {
        let header = self
            .pending_sequence
            .expect("caller checks that a sequence header is pending");
        UnsupportedError {
            position: header.position,
            context: SyntaxContext::Stream,
            kind: UnsupportedKind::Mpeg1Sequence,
        }
        .into()
    }

    fn finish(&self, position: u64) -> Result<(), DecodeError> {
        if self.pending_sequence.is_some() {
            return Err(incomplete_stream(
                position,
                StreamExpectation::SequenceExtension,
            ));
        }
        if self.pending_picture.is_some() {
            return Err(incomplete_stream(
                position,
                StreamExpectation::PictureCodingExtension,
            ));
        }
        if self.picture_coding && !self.saw_slice {
            return Err(incomplete_stream(position, StreamExpectation::Slice));
        }
        if !self.ended {
            return Err(incomplete_stream(position, StreamExpectation::EndOfStream));
        }
        Ok(())
    }
}

fn extension_identifier(unit: StartCodeUnit<'_>) -> Result<u8, DecodeError> {
    unit.payload.first().map_or_else(
        || {
            Err(IncompleteError {
                position: StreamPosition::byte(unit.start_code.payload_offset),
                context: SyntaxContext::Stream,
                needed_bits: 4,
                remaining_bits: 0,
            }
            .into())
        },
        |byte| Ok(byte >> 4),
    )
}

fn unexpected_unit(unit: StartCodeUnit<'_>, expected: StreamExpectation) -> DecodeError {
    MalformedError {
        position: StreamPosition::byte(unit.start_code.prefix_offset),
        context: SyntaxContext::Stream,
        kind: MalformedKind::UnexpectedUnit {
            expected,
            actual: unit.start_code.code,
        },
    }
    .into()
}

fn incomplete_stream(position: u64, expected: StreamExpectation) -> DecodeError {
    let _ = expected;
    IncompleteError {
        position: StreamPosition::byte(position),
        context: SyntaxContext::Stream,
        needed_bits: 8,
        remaining_bits: 0,
    }
    .into()
}
