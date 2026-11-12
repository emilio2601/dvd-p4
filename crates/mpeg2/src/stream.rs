//! Ordered, incremental MPEG-2 header tracing.

use crate::{
    CopyrightExtension, DecodeError, DecodeLimits, GroupHeader, IncompleteCodedFrameError,
    IncompleteError, IntraQuantizerMatrix, MalformedError, MalformedKind, NonIntraQuantizerMatrix,
    PictureCodingExtension, PictureCodingType, PictureDisplayExtension, PictureHeader,
    PictureStructure, SequenceDisplayExtension, SequenceExtension, SequenceHeader,
    SequenceParameters, SliceHeader, StartCode, StartCodeUnit, StartCodeUnitAssembler,
    StreamExpectation, StreamPosition, SyntaxContext, SyntaxField, UnsupportedError,
    UnsupportedKind, parse_copyright_extension, parse_group_header, parse_picture_coding_extension,
    parse_picture_display_extension, parse_picture_header, parse_quant_matrix_extension,
    parse_sequence_display_extension, parse_sequence_extension, parse_sequence_header,
    parse_slice_header, picture::validate_picture_subset, validate_group_header,
    validate_quant_matrix_extension_subset, validate_sequence_subset,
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
    /// Parsed optional display and colour metadata for the active sequence.
    SequenceDisplayExtension(SequenceDisplayExtension),
    /// Parsed group-of-pictures header.
    Group(GroupHeader),
    /// Parsed picture header, pending its required coding extension.
    Picture(PictureHeader),
    /// Parsed and supported picture-coding extension with its validated context.
    PictureCodingExtension {
        /// Picture header paired with this coding extension.
        picture: PictureHeader,
        /// Validated picture-coding fields.
        coding: PictureCodingExtension,
        /// Active sequence parameters, including persistent matrix updates.
        parameters: SequenceParameters,
    },
    /// Parsed picture-level matrix extension and optional supported intra update.
    QuantMatrixExtension {
        /// Absolute position of the parsed matrix extension.
        position: StreamPosition,
        /// Four load flags packed as intra, non-intra, chroma-intra, and
        /// chroma-non-intra in bits zero through three.
        load_flags: u8,
        /// Validated common intra matrix when the extension replaces it.
        intra_quantizer_matrix: Option<IntraQuantizerMatrix>,
        /// Validated common non-intra matrix when the extension replaces it.
        non_intra_quantizer_matrix: Option<NonIntraQuantizerMatrix>,
    },
    /// Parsed picture-specific display-position metadata.
    PictureDisplayExtension(PictureDisplayExtension),
    /// Parsed copyright metadata applying to following coded pictures.
    CopyrightExtension(CopyrightExtension),
    /// Recognized picture extension intentionally left uninterpreted.
    OpaquePictureExtension {
        /// Extension start code.
        start_code: StartCode,
        /// Four-bit extension identifier.
        identifier: u8,
        /// Number of bounded payload bytes, including the identifier nibble.
        payload_len: usize,
    },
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
            if parse_error.is_none() {
                match state.process_unit(unit) {
                    Ok(event) => emit(event),
                    Err(error) => parse_error = Some(error),
                }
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
    /// missing required unit, or any validation error. EOF after a valid final
    /// slice header is accepted even when no sequence-end code is present; the
    /// reconstructing decoder separately validates the complete slice payload
    /// and picture coverage.
    pub fn finish(self, mut emit: impl FnMut(HeaderTraceEvent)) -> Result<(), DecodeError> {
        let position = self.assembler.position();
        let mut state = self.state;
        let mut parse_error = None;
        let assembly_result = self.assembler.finish(|unit| {
            if parse_error.is_none() {
                match state.process_unit(unit) {
                    Ok(event) => emit(event),
                    Err(error) => parse_error = Some(error),
                }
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
pub(crate) struct HeaderState {
    limits: DecodeLimits,
    pending_sequence: Option<SequenceHeader>,
    sequence: Option<SequenceParameters>,
    pending_picture: Option<PictureHeader>,
    sequence_display_window: SequenceDisplayWindow,
    extension_presence: ExtensionPresence,
    picture_coding: bool,
    saw_slice: bool,
    current_picture: Option<CurrentPicture>,
    pending_first_field: Option<CurrentPicture>,
    next_picture: NextPicture,
    ended: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NextPicture {
    Any,
    Anchor,
    Intra,
    ContainerFrameComplete,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SequenceDisplayWindow {
    Closed,
    Open,
}

#[derive(Clone, Copy, Debug, Default)]
struct ExtensionPresence(u8);

impl ExtensionPresence {
    const SEQUENCE_DISPLAY: u8 = 1 << 0;
    const COPYRIGHT: u8 = 1 << 1;
    const PICTURE_DISPLAY: u8 = 1 << 2;
    const CAMERA_PARAMETERS: u8 = 1 << 3;
    const ITU_T: u8 = 1 << 4;

    const fn contains(self, flag: u8) -> bool {
        self.0 & flag != 0
    }

    const fn with(self, flag: u8) -> Self {
        Self(self.0 | flag)
    }

    const fn without_picture_extensions(self) -> Self {
        Self(self.0 & Self::SEQUENCE_DISPLAY)
    }
}

#[derive(Clone, Copy, Debug)]
struct CurrentPicture {
    picture: PictureHeader,
    coding: PictureCodingExtension,
}

impl HeaderState {
    /// The container closed a fully reconstructed frame picture.
    pub(crate) fn close_frame_boundary(&mut self) {
        self.current_picture = None;
        self.picture_coding = false;
        self.saw_slice = false;
        self.next_picture = NextPicture::ContainerFrameComplete;
    }
    pub(crate) const fn new(limits: DecodeLimits) -> Self {
        Self {
            limits,
            pending_sequence: None,
            sequence: None,
            pending_picture: None,
            sequence_display_window: SequenceDisplayWindow::Closed,
            extension_presence: ExtensionPresence(0),
            picture_coding: false,
            saw_slice: false,
            current_picture: None,
            pending_first_field: None,
            next_picture: NextPicture::Any,
            ended: false,
        }
    }

    pub(crate) fn process_unit(
        &mut self,
        unit: StartCodeUnit<'_>,
    ) -> Result<HeaderTraceEvent, DecodeError> {
        if self.ended {
            if unit.start_code.code != 0xb3 {
                return Err(unexpected_unit(unit, StreamExpectation::EndOfStream));
            }
            self.ended = false;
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
        if self.picture_coding && self.saw_slice && !(0x01..=0xaf).contains(&unit.start_code.code) {
            self.finish_picture_before(unit)?;
        }

        match unit.start_code.code {
            0x00 => self.process_picture(unit),
            0x01..=0xaf => self.process_slice(unit),
            0xb2 => self.process_user_data(unit),
            0xb3 => self.process_sequence_header(unit),
            0xb5 => self.process_extension(unit),
            0xb7 => self.process_sequence_end(unit),
            0xb8 => self.process_group(unit),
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
    ) -> Result<HeaderTraceEvent, DecodeError> {
        self.require_picture_complete(unit)?;
        let header = parse_sequence_header(unit)?;
        self.pending_sequence = Some(header);
        self.sequence = None;
        self.sequence_display_window = SequenceDisplayWindow::Closed;
        self.extension_presence = ExtensionPresence::default();
        self.picture_coding = false;
        self.saw_slice = false;
        self.current_picture = None;
        self.pending_first_field = None;
        self.next_picture = NextPicture::Anchor;
        Ok(HeaderTraceEvent::SequenceHeader(header))
    }

    fn process_extension(
        &mut self,
        unit: StartCodeUnit<'_>,
    ) -> Result<HeaderTraceEvent, DecodeError> {
        if let Some(header) = self.pending_sequence {
            let extension = parse_sequence_extension(unit)?;
            let parameters = validate_sequence_subset(&header, &extension, self.limits)?;
            self.pending_sequence = None;
            self.sequence = Some(parameters);
            self.sequence_display_window = SequenceDisplayWindow::Open;
            return Ok(HeaderTraceEvent::SequenceExtension {
                extension,
                parameters,
            });
        }
        if let Some(picture) = self.pending_picture {
            let coding = parse_picture_coding_extension(unit)?;
            let parameters = self
                .sequence
                .expect("picture header requires validated sequence state");
            validate_picture_subset(&picture, &coding, parameters)?;
            self.validate_second_field_coding(&coding)?;
            self.pending_picture = None;
            self.picture_coding = true;
            self.current_picture = Some(CurrentPicture { picture, coding });
            return Ok(HeaderTraceEvent::PictureCodingExtension {
                picture,
                coding,
                parameters,
            });
        }

        let identifier = extension_identifier(unit)?;
        if self.sequence_display_window == SequenceDisplayWindow::Open && identifier == 2 {
            if self
                .extension_presence
                .contains(ExtensionPresence::SEQUENCE_DISPLAY)
            {
                return Err(duplicate_extension(unit, identifier));
            }
            let extension = parse_sequence_display_extension(unit)?;
            self.extension_presence = self
                .extension_presence
                .with(ExtensionPresence::SEQUENCE_DISPLAY);
            return Ok(HeaderTraceEvent::SequenceDisplayExtension(extension));
        }
        if self.picture_coding && !self.saw_slice && identifier == 3 {
            let extension = parse_quant_matrix_extension(unit)?;
            let load_flags = u8::from(extension.intra_quantizer_matrix.is_some())
                | (u8::from(extension.non_intra_quantizer_matrix.is_some()) << 1)
                | (u8::from(extension.chroma_intra_quantizer_matrix.is_some()) << 2)
                | (u8::from(extension.chroma_non_intra_quantizer_matrix.is_some()) << 3);
            let updates = validate_quant_matrix_extension_subset(&extension)?;
            let sequence = self
                .sequence
                .as_mut()
                .expect("picture coding requires validated sequence state");
            if let Some(matrix) = updates.intra {
                sequence.intra_quantizer_matrix = matrix;
            }
            if let Some(matrix) = updates.non_intra {
                sequence.non_intra_quantizer_matrix = matrix;
            }
            return Ok(HeaderTraceEvent::QuantMatrixExtension {
                position: extension.position,
                load_flags,
                intra_quantizer_matrix: updates.intra,
                non_intra_quantizer_matrix: updates.non_intra,
            });
        }
        if self.picture_coding
            && !self.saw_slice
            && let Some(event) = self.process_picture_metadata_extension(unit, identifier)?
        {
            return Ok(event);
        }
        if self.picture_coding
            && !self.saw_slice
            && let Some(event) = self.process_opaque_picture_extension(unit, identifier)?
        {
            return Ok(event);
        }
        Err(UnsupportedError {
            position: StreamPosition::byte(unit.start_code.payload_offset),
            context: SyntaxContext::Stream,
            kind: UnsupportedKind::Extension { identifier },
        }
        .into())
    }

    fn process_picture_metadata_extension(
        &mut self,
        unit: StartCodeUnit<'_>,
        identifier: u8,
    ) -> Result<Option<HeaderTraceEvent>, DecodeError> {
        let flag = match identifier {
            4 => ExtensionPresence::COPYRIGHT,
            7 => ExtensionPresence::PICTURE_DISPLAY,
            _ => return Ok(None),
        };
        if self.extension_presence.contains(flag) {
            return Err(duplicate_extension(unit, identifier));
        }

        let event = match identifier {
            4 => {
                let extension = parse_copyright_extension(unit)?;
                HeaderTraceEvent::CopyrightExtension(extension)
            }
            7 => {
                if !self
                    .extension_presence
                    .contains(ExtensionPresence::SEQUENCE_DISPLAY)
                {
                    return Err(MalformedError {
                        position: StreamPosition::byte(unit.start_code.payload_offset),
                        context: SyntaxContext::Stream,
                        kind: MalformedKind::ForbiddenValue {
                            field: SyntaxField::ExtensionIdentifier,
                            value: 7,
                        },
                    }
                    .into());
                }
                let coding = self
                    .current_picture
                    .expect("picture extension follows validated picture coding")
                    .coding;
                let progressive_sequence = self
                    .sequence
                    .expect("picture coding requires validated sequence state")
                    .progressive_sequence;
                let extension =
                    parse_picture_display_extension(unit, progressive_sequence, coding)?;
                HeaderTraceEvent::PictureDisplayExtension(extension)
            }
            _ => unreachable!("metadata identifier was classified above"),
        };
        self.extension_presence = self.extension_presence.with(flag);
        Ok(Some(event))
    }

    fn process_opaque_picture_extension(
        &mut self,
        unit: StartCodeUnit<'_>,
        identifier: u8,
    ) -> Result<Option<HeaderTraceEvent>, DecodeError> {
        let flag = match identifier {
            11 => ExtensionPresence::CAMERA_PARAMETERS,
            12 => ExtensionPresence::ITU_T,
            _ => return Ok(None),
        };
        if self.extension_presence.contains(flag) {
            return Err(duplicate_extension(unit, identifier));
        }
        self.extension_presence = self.extension_presence.with(flag);
        Ok(Some(HeaderTraceEvent::OpaquePictureExtension {
            start_code: unit.start_code,
            identifier,
            payload_len: unit.payload.len(),
        }))
    }

    fn process_group(&mut self, unit: StartCodeUnit<'_>) -> Result<HeaderTraceEvent, DecodeError> {
        let sequence = self.require_sequence(unit)?;
        self.require_picture_complete(unit)?;
        self.sequence_display_window = SequenceDisplayWindow::Closed;
        let group = parse_group_header(unit)?;
        validate_group_header(&group, sequence.frame_rate)?;
        self.picture_coding = false;
        self.saw_slice = false;
        self.next_picture = NextPicture::Intra;
        Ok(HeaderTraceEvent::Group(group))
    }

    fn process_picture(
        &mut self,
        unit: StartCodeUnit<'_>,
    ) -> Result<HeaderTraceEvent, DecodeError> {
        self.require_sequence(unit)?;
        self.require_picture_complete(unit)?;
        self.sequence_display_window = SequenceDisplayWindow::Closed;
        let picture = parse_picture_header(unit)?;
        self.validate_second_field_header(&picture)?;
        let coding_value = match picture.coding_type {
            PictureCodingType::I => 1,
            PictureCodingType::P => 2,
            PictureCodingType::B => 3,
        };
        if self.next_picture == NextPicture::Intra && picture.coding_type != PictureCodingType::I {
            return Err(MalformedError {
                position: StreamPosition::from_relative_bits(picture.position.byte_offset, 10),
                context: SyntaxContext::Stream,
                kind: MalformedKind::ExpectedValue {
                    field: SyntaxField::PictureCodingType,
                    expected: 1,
                    actual: coding_value,
                },
            }
            .into());
        }
        let low_delay = self
            .sequence
            .expect("picture header requires validated sequence state")
            .low_delay;
        if picture.coding_type == PictureCodingType::B
            && (self.next_picture == NextPicture::Anchor || low_delay)
        {
            return Err(MalformedError {
                position: StreamPosition::from_relative_bits(picture.position.byte_offset, 10),
                context: SyntaxContext::Stream,
                kind: MalformedKind::ValueOutOfRange {
                    field: SyntaxField::PictureCodingType,
                    minimum: 1,
                    maximum: 2,
                    actual: coding_value,
                },
            }
            .into());
        }
        self.pending_picture = Some(picture);
        self.picture_coding = false;
        self.saw_slice = false;
        self.extension_presence = self.extension_presence.without_picture_extensions();
        self.next_picture = NextPicture::Any;
        Ok(HeaderTraceEvent::Picture(picture))
    }

    fn process_slice(&mut self, unit: StartCodeUnit<'_>) -> Result<HeaderTraceEvent, DecodeError> {
        let sequence = self.require_sequence(unit)?;
        if !self.picture_coding {
            return Err(unexpected_unit(
                unit,
                StreamExpectation::PictureCodingExtension,
            ));
        }
        let slice = parse_slice_header(unit, sequence.height)?;
        self.saw_slice = true;
        Ok(HeaderTraceEvent::Slice(slice))
    }

    fn process_user_data(&self, unit: StartCodeUnit<'_>) -> Result<HeaderTraceEvent, DecodeError> {
        self.require_sequence(unit)?;
        Ok(HeaderTraceEvent::UserData {
            start_code: unit.start_code,
            payload_len: unit.payload.len(),
        })
    }

    fn process_sequence_end(
        &mut self,
        unit: StartCodeUnit<'_>,
    ) -> Result<HeaderTraceEvent, DecodeError> {
        self.require_sequence(unit)?;
        self.require_picture_complete(unit)?;
        self.sequence_display_window = SequenceDisplayWindow::Closed;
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
        Ok(HeaderTraceEvent::SequenceEnd(unit.start_code))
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

    fn finish_picture_before(&mut self, unit: StartCodeUnit<'_>) -> Result<(), DecodeError> {
        let current = self
            .current_picture
            .take()
            .expect("picture coding state retains its parsed picture");
        self.picture_coding = false;
        self.saw_slice = false;
        match current.coding.picture_structure {
            PictureStructure::Frame => {
                if self.pending_first_field.is_some() {
                    return Err(unexpected_unit(unit, StreamExpectation::SecondField));
                }
            }
            PictureStructure::TopField | PictureStructure::BottomField => {
                if self.pending_first_field.take().is_none() {
                    if unit.start_code.code != 0x00 {
                        return Err(unexpected_unit(unit, StreamExpectation::SecondField));
                    }
                    self.pending_first_field = Some(current);
                }
            }
        }
        Ok(())
    }

    fn validate_second_field_header(&self, second: &PictureHeader) -> Result<(), DecodeError> {
        let Some(first) = self.pending_first_field else {
            return Ok(());
        };
        let allowed = matches!(
            (first.picture.coding_type, second.coding_type),
            (
                PictureCodingType::I,
                PictureCodingType::I | PictureCodingType::P
            ) | (PictureCodingType::P, PictureCodingType::P)
                | (PictureCodingType::B, PictureCodingType::B)
        );
        if !allowed {
            let (minimum, maximum) = if first.picture.coding_type == PictureCodingType::I {
                (1, 2)
            } else {
                let expected = coding_type_value(first.picture.coding_type);
                (expected, expected)
            };
            return Err(MalformedError {
                position: StreamPosition::from_relative_bits(second.position.byte_offset, 10),
                context: SyntaxContext::Stream,
                kind: MalformedKind::ValueOutOfRange {
                    field: SyntaxField::PictureCodingType,
                    minimum,
                    maximum,
                    actual: coding_type_value(second.coding_type),
                },
            }
            .into());
        }
        let low_delay = self
            .sequence
            .expect("a pending field belongs to an active sequence")
            .low_delay;
        if !low_delay && first.picture.temporal_reference != second.temporal_reference {
            return Err(MalformedError {
                position: second.position,
                context: SyntaxContext::Stream,
                kind: MalformedKind::ExpectedValue {
                    field: SyntaxField::TemporalReference,
                    expected: u32::from(first.picture.temporal_reference),
                    actual: u32::from(second.temporal_reference),
                },
            }
            .into());
        }
        Ok(())
    }

    fn validate_second_field_coding(
        &self,
        second: &PictureCodingExtension,
    ) -> Result<(), DecodeError> {
        let Some(first) = self.pending_first_field else {
            return Ok(());
        };
        let expected = match first.coding.picture_structure {
            PictureStructure::TopField => PictureStructure::BottomField,
            PictureStructure::BottomField => PictureStructure::TopField,
            PictureStructure::Frame => unreachable!("pending first picture is a field"),
        };
        if second.picture_structure != expected {
            return Err(MalformedError {
                position: StreamPosition::from_relative_bits(second.position.byte_offset, 22),
                context: SyntaxContext::Stream,
                kind: MalformedKind::ExpectedValue {
                    field: SyntaxField::PictureStructure,
                    expected: picture_structure_value(expected),
                    actual: picture_structure_value(second.picture_structure),
                },
            }
            .into());
        }
        Ok(())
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

    pub(crate) fn finish(&self, position: u64) -> Result<(), DecodeError> {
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
        let awaiting_second_field = match (self.pending_first_field, self.current_picture) {
            (None, Some(current)) => current.coding.picture_structure != PictureStructure::Frame,
            (Some(_), Some(_)) | (None, None) => false,
            (Some(_), None) => true,
        };
        if awaiting_second_field {
            return Err(IncompleteCodedFrameError {
                position: StreamPosition::byte(position),
                expected: StreamExpectation::SecondField,
            }
            .into());
        }
        if !(self.ended
            || self.next_picture == NextPicture::ContainerFrameComplete
            || self.picture_coding && self.saw_slice)
        {
            return Err(incomplete_stream(position, StreamExpectation::EndOfStream));
        }
        Ok(())
    }

    pub(crate) const fn ended(&self) -> bool {
        self.ended
    }
}

const fn coding_type_value(coding_type: PictureCodingType) -> u32 {
    match coding_type {
        PictureCodingType::I => 1,
        PictureCodingType::P => 2,
        PictureCodingType::B => 3,
    }
}

const fn picture_structure_value(structure: PictureStructure) -> u32 {
    match structure {
        PictureStructure::TopField => 1,
        PictureStructure::BottomField => 2,
        PictureStructure::Frame => 3,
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

fn duplicate_extension(unit: StartCodeUnit<'_>, identifier: u8) -> DecodeError {
    MalformedError {
        position: StreamPosition::byte(unit.start_code.payload_offset),
        context: SyntaxContext::Stream,
        kind: MalformedKind::ForbiddenValue {
            field: SyntaxField::ExtensionIdentifier,
            value: u32::from(identifier),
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
