use std::{
    env,
    error::Error,
    fs::File,
    io::{self, Read, Write},
    path::Path,
};

use dvd_p4_mpeg2::{
    AspectRatio, ChromaFormat, DecodeError, DecodeLimits, FrameAllocator, FrameLayout, FrameRate,
    HeaderTraceEvent, Mpeg2HeaderParser, PictureCodingType, PictureStructure,
};

#[derive(Clone, Copy, Debug, Default)]
pub struct HostFrameAllocator;

impl FrameAllocator for HostFrameAllocator {
    type Frame = Vec<u8>;
    type Error = std::collections::TryReserveError;

    fn allocate(&mut self, layout: FrameLayout) -> Result<Self::Frame, Self::Error> {
        let mut frame = Vec::new();
        frame.try_reserve_exact(layout.allocation_len())?;
        frame.resize(layout.allocation_len(), 0);
        Ok(frame)
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os();
    let program = args.next().unwrap_or_default();
    let command = args.next();
    let path = args.next();

    match (command.as_deref(), path) {
        (Some(command), Some(path)) if command == "inspect-m2v" => {
            if args.next().is_some() {
                return Err("inspect-m2v accepts exactly one path".into());
            }
            inspect_m2v(Path::new(&path))
        }
        _ => {
            eprintln!(
                "usage: {} inspect-m2v PATH",
                Path::new(&program)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            );
            Err("invalid arguments".into())
        }
    }
}

fn inspect_m2v(path: &Path) -> Result<(), Box<dyn Error>> {
    let mut file = File::open(path)?;
    let mut parser = Mpeg2HeaderParser::new(DecodeLimits::default());
    let mut buffer = vec![0_u8; 64 * 1_024];
    let mut count = 0_u64;

    loop {
        let read = read_retrying_interrupted(&mut file, &mut buffer)?;
        if read == 0 {
            break;
        }
        parser
            .push(&buffer[..read], |event| {
                count += 1;
                println!("{}", format_trace_event(event));
            })
            .map_err(invalid_mpeg2)?;
    }

    let bytes = parser.position();
    parser
        .finish(|event| {
            count += 1;
            println!("{}", format_trace_event(event));
        })
        .map_err(invalid_mpeg2)?;
    io::stdout().flush()?;
    eprintln!("header_events={count} bytes={bytes}");
    Ok(())
}

fn read_retrying_interrupted(file: &mut File, dst: &mut [u8]) -> io::Result<usize> {
    loop {
        match file.read(dst) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

fn invalid_mpeg2(error: DecodeError) -> io::Error {
    let position = error.position();
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "MPEG-2 error at byte {:#x}, bit {}: {error:?}",
            position.byte_offset, position.bit_offset
        ),
    )
}

fn format_trace_event(event: HeaderTraceEvent) -> String {
    match event {
        HeaderTraceEvent::SequenceHeader(header) => format!(
            "sequence_header prefix={} payload={} width={} height={} aspect={} frame_rate={} bit_rate_value={} vbv_buffer_size_value={} custom_matrices={}",
            header.position.byte_offset.saturating_sub(4),
            header.position.byte_offset,
            header.horizontal_size_value,
            header.vertical_size_value,
            aspect_name(header.aspect_ratio),
            frame_rate_name(header.frame_rate),
            header.bit_rate_value,
            header.vbv_buffer_size_value,
            matrix_name(
                header.intra_quantizer_matrix.is_some(),
                header.non_intra_quantizer_matrix.is_some()
            )
        ),
        HeaderTraceEvent::SequenceExtension {
            extension,
            parameters,
        } => format!(
            "sequence_extension prefix={} payload={} profile_level={:#04x} progressive={} chroma={} size_extension={:#x} bit_rate_extension={} vbv_extension={} low_delay={} frame_rate_extension={}/{}",
            extension.position.byte_offset.saturating_sub(4),
            extension.position.byte_offset,
            extension.profile_and_level_indication,
            extension.progressive_sequence,
            chroma_name(extension.chroma_format),
            (u16::from(extension.horizontal_size_extension) << 2)
                | u16::from(extension.vertical_size_extension),
            extension.bit_rate_extension,
            extension.vbv_buffer_size_extension,
            parameters.low_delay,
            parameters.frame_rate_extension_n,
            parameters.frame_rate_extension_d
        ),
        HeaderTraceEvent::Group(group) => format!(
            "group prefix={} payload={} time_code={:02}:{:02}:{:02}:{:02} drop_frame={} closed={} broken={}",
            group.position.byte_offset.saturating_sub(4),
            group.position.byte_offset,
            group.time_code.hours,
            group.time_code.minutes,
            group.time_code.seconds,
            group.time_code.pictures,
            group.time_code.drop_frame,
            group.closed_gop,
            group.broken_link
        ),
        HeaderTraceEvent::Picture(picture) => format!(
            "picture prefix={} payload={} temporal_reference={} coding_type={} vbv_delay={:#06x} extra_information_bytes={}",
            picture.position.byte_offset.saturating_sub(4),
            picture.position.byte_offset,
            picture.temporal_reference,
            picture_type_name(picture.coding_type),
            picture.vbv_delay,
            picture.extra_information_bytes
        ),
        HeaderTraceEvent::PictureCodingExtension(coding) => format!(
            "picture_coding_extension prefix={} payload={} f_code={},{},{},{} intra_dc_precision={} picture_structure={} frame_pred_frame_dct={} chroma_420_type={} progressive_frame={}",
            coding.position.byte_offset.saturating_sub(4),
            coding.position.byte_offset,
            coding.f_code[0][0],
            coding.f_code[0][1],
            coding.f_code[1][0],
            coding.f_code[1][1],
            coding.intra_dc_precision.syntax_value(),
            picture_structure_name(coding.picture_structure),
            coding.flags.frame_pred_frame_dct(),
            coding.flags.chroma_420_type(),
            coding.flags.progressive_frame()
        ),
        HeaderTraceEvent::Slice(slice) => format!(
            "slice prefix={} payload={} row={} quantizer_scale_code={} intra_slice={} picture_id={} extra_information_bytes={} macroblock_bit_offset={}",
            slice.position.byte_offset.saturating_sub(4),
            slice.position.byte_offset,
            slice.macroblock_row,
            slice.quantizer_scale_code,
            slice.intra_slice,
            slice
                .slice_picture_id
                .map_or_else(|| "none".to_owned(), |id| id.to_string()),
            slice.extra_information_bytes,
            slice.macroblock_bit_offset
        ),
        HeaderTraceEvent::UserData {
            start_code,
            payload_len,
        } => format!(
            "user_data prefix={} payload={} payload_len={payload_len}",
            start_code.prefix_offset, start_code.payload_offset
        ),
        HeaderTraceEvent::SequenceEnd(start_code) => format!(
            "sequence_end prefix={} payload={}",
            start_code.prefix_offset, start_code.payload_offset
        ),
    }
}

const fn aspect_name(aspect: AspectRatio) -> &'static str {
    match aspect {
        AspectRatio::Square => "square",
        AspectRatio::Ratio4By3 => "4:3",
        AspectRatio::Ratio16By9 => "16:9",
        AspectRatio::Ratio221By1 => "2.21:1",
    }
}

const fn frame_rate_name(frame_rate: FrameRate) -> &'static str {
    match frame_rate {
        FrameRate::Fps23_976 => "24000/1001",
        FrameRate::Fps24 => "24",
        FrameRate::Fps25 => "25",
        FrameRate::Fps29_97 => "30000/1001",
        FrameRate::Fps30 => "30",
        FrameRate::Fps50 => "50",
        FrameRate::Fps59_94 => "60000/1001",
        FrameRate::Fps60 => "60",
    }
}

const fn chroma_name(chroma: ChromaFormat) -> &'static str {
    match chroma {
        ChromaFormat::Chroma420 => "4:2:0",
        ChromaFormat::Chroma422 => "4:2:2",
        ChromaFormat::Chroma444 => "4:4:4",
    }
}

const fn picture_type_name(coding_type: PictureCodingType) -> &'static str {
    match coding_type {
        PictureCodingType::I => "I",
        PictureCodingType::P => "P",
        PictureCodingType::B => "B",
    }
}

const fn picture_structure_name(structure: PictureStructure) -> &'static str {
    match structure {
        PictureStructure::TopField => "top-field",
        PictureStructure::BottomField => "bottom-field",
        PictureStructure::Frame => "frame",
    }
}

const fn matrix_name(intra: bool, non_intra: bool) -> &'static str {
    match (intra, non_intra) {
        (false, false) => "none",
        (true, false) => "intra",
        (false, true) => "non-intra",
        (true, true) => "intra,non-intra",
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AspectRatio, DecodeLimits, FrameAllocator, FrameLayout, FrameRate, HeaderTraceEvent,
        HostFrameAllocator, Mpeg2HeaderParser, format_trace_event,
    };
    use dvd_p4_mpeg2::{SequenceParameters, StreamPosition};

    const FIXTURE_HEX: &str =
        include_str!("../../../testdata/generated/streams/header-trace-progressive-intra.hex");
    const EXPECTED_TRACE: &str =
        include_str!("../../../testdata/expected/header-trace-progressive-intra.trace");

    #[test]
    fn formats_the_checked_in_header_trace() {
        let bytes: Vec<u8> = FIXTURE_HEX
            .split_ascii_whitespace()
            .map(|byte| u8::from_str_radix(byte, 16).expect("valid fixture hexadecimal"))
            .collect();
        let mut parser = Mpeg2HeaderParser::new(DecodeLimits::default());
        let mut events = Vec::<HeaderTraceEvent>::new();
        parser
            .push(&bytes, |event| events.push(event))
            .expect("valid fixture");
        parser
            .finish(|event| events.push(event))
            .expect("complete fixture");

        let actual = events
            .into_iter()
            .map(format_trace_event)
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(actual, EXPECTED_TRACE.trim_end());
    }

    #[test]
    fn host_allocator_returns_zeroed_checked_storage() {
        let sequence = SequenceParameters {
            position: StreamPosition::byte(4),
            width: 17,
            height: 17,
            bit_rate_value: 1,
            vbv_buffer_size_value: 1,
            aspect_ratio: AspectRatio::Ratio4By3,
            frame_rate: FrameRate::Fps25,
            frame_rate_extension_n: 0,
            frame_rate_extension_d: 0,
            low_delay: false,
        };
        let layout = FrameLayout::for_sequence(sequence, DecodeLimits::default())
            .expect("tiny checked layout");
        let frame = HostFrameAllocator
            .allocate(layout)
            .expect("host allocation succeeds");
        assert_eq!(frame.len(), 1_536);
        assert!(frame.iter().all(|sample| *sample == 0));
    }
}
