//! Physical-order VOB syntax scan. No slice, PCM, caption text, or pixel output.
use super::report::row;
use super::{Counts, DvdBlockDevice, Location, Result, Vob};
use dvd_p4_mpeg_ps::{Event, MAX_UNIT_BYTES, ProgramStreamParser, Status};
use dvd_p4_mpeg2::{
    StartCodeUnit, StartCodeUnitAssembler, parse_copyright_extension, parse_group_header,
    parse_picture_coding_extension, parse_picture_header, parse_quant_matrix_extension,
    parse_sequence_display_extension, parse_sequence_extension, parse_sequence_header,
};
use dvd_p4_udf::UdfReader;
use std::{
    collections::{BTreeMap, VecDeque},
    fs::File,
    time::{Duration, Instant},
};

struct Span {
    start: u64,
    end: u64,
    location: Location,
}
struct Video {
    units: StartCodeUnitAssembler,
    spans: VecDeque<Span>,
}
impl Default for Video {
    fn default() -> Self {
        Self {
            units: StartCodeUnitAssembler::new(4 * 1024 * 1024),
            spans: VecDeque::new(),
        }
    }
}
impl Video {
    fn push(&mut self, bytes: &[u8], location: &Location, counts: &mut Counts) {
        let start = self.units.position();
        self.spans.push_back(Span {
            start,
            end: start + bytes.len() as u64,
            location: location.clone(),
        });
        while self.spans.len() > 128 {
            self.spans.pop_front();
        }
        let spans = &self.spans;
        if let Err(error) = self.units.push_selected(
            bytes,
            |code| matches!(code, 0 | 0xb2 | 0xb3 | 0xb5 | 0xb8),
            |unit| {
                let mut origin = spans
                    .iter()
                    .find(|span| {
                        span.start <= unit.start_code.prefix_offset
                            && unit.start_code.prefix_offset < span.end
                    })
                    .map_or_else(
                        || {
                            let mut origin = location.clone();
                            origin.approximate = true;
                            origin
                        },
                        |span| span.location.clone(),
                    );
                origin.es = Some(unit.start_code.prefix_offset);
                video_unit(unit, counts, &origin.text());
            },
        ) {
            counts.finding(
                format!("video_assembler_rejection {}", error_kind(error)),
                &location.text(),
            );
            *self = Self::default();
        }
    }
    fn finish(&mut self, counts: &mut Counts) {
        if let Err(error) = std::mem::replace(
            &mut self.units,
            StartCodeUnitAssembler::new(4 * 1024 * 1024),
        )
        .finish(|unit| {
            video_unit(
                unit,
                counts,
                &format!("es={}", unit.start_code.prefix_offset),
            );
        }) {
            counts.finding(
                format!("video_end_rejection {}", error_kind(error)),
                "file_end",
            );
        }
    }
}
fn error_kind(error: dvd_p4_mpeg2::DecodeError) -> String {
    use dvd_p4_mpeg2::DecodeError;
    match error {
        DecodeError::Incomplete(value) => format!("incomplete {:?}", value.context),
        DecodeError::IncompleteCodedFrame(value) => {
            format!("incomplete_coded_frame {:?}", value.expected)
        }
        DecodeError::Malformed(value) => format!("malformed {:?} {:?}", value.context, value.kind),
        DecodeError::Limit(value) => format!("limit {:?} {:?}", value.context, value.kind),
        DecodeError::Unsupported(value) => {
            format!("unsupported {:?} {:?}", value.context, value.kind)
        }
    }
}
#[allow(clippy::too_many_lines)] // Dispatch named syntax units without retaining codec bodies.
fn video_unit(unit: StartCodeUnit<'_>, counts: &mut Counts, location: &str) {
    let code = unit.start_code.code;
    let parsed: std::result::Result<(), dvd_p4_mpeg2::DecodeError> = match code {
        0xb3 => parse_sequence_header(unit).map(|header| {
            counts.feature(
                format!(
                    "sequence size={}x{} rate={:?} aspect={:?} custom_intra={} custom_non_intra={}",
                    header.horizontal_size_value,
                    header.vertical_size_value,
                    header.frame_rate,
                    header.aspect_ratio,
                    header.intra_quantizer_matrix.is_some(),
                    header.non_intra_quantizer_matrix.is_some()
                ),
                location,
            );
        }),
        0x00 => parse_picture_header(unit)
            .map(|header| counts.feature(format!("picture {:?}", header.coding_type), location)),
        0xb8 => parse_group_header(unit).map(|header| {
            counts.feature(
                format!(
                    "gop closed={} broken={}",
                    header.closed_gop, header.broken_link
                ),
                location,
            );
        }),
        0xb2 => {
            if unit.payload.starts_with(b"CC") {
                match dvd_p4_cea608::Packet::parse(unit.payload) {
                    Ok(Some(packet)) => {
                        counts.feature(
                            format!(
                                "caption fields={} start={} all_ff={}",
                                packet.fields().len(),
                                packet.fields().first().map_or(0, |field| field.index),
                                unit.payload.get(5..).is_some_and(|bytes| bytes
                                    .as_chunks::<3>()
                                    .0
                                    .iter()
                                    .take(packet.fields().len())
                                    .all(|v| v[0] == 0xff))
                            ),
                            location,
                        );
                        if packet
                            .fields()
                            .iter()
                            .any(|field| field.pair.iter().any(|byte| byte.count_ones() % 2 == 0))
                        {
                            counts.finding("caption_bad_parity", location);
                        }
                    }
                    Ok(None) => {}
                    Err(error) => counts.finding(format!("caption_rejection {error:?}"), location),
                }
            } else {
                counts.feature("uninterpreted_video_user_data", location);
            }
            Ok(())
        }
        0xb5 => match unit.payload.first().map(|byte| byte >> 4) {
            Some(1) => parse_sequence_extension(unit).map(|header| {
                counts.feature(
                    format!(
                        "sequence_extension profile={:#x} progressive={} chroma={:?}",
                        header.profile_and_level_indication,
                        header.progressive_sequence,
                        header.chroma_format
                    ),
                    location,
                );
            }),
            Some(2) => parse_sequence_display_extension(unit).map(|header| {
                counts.feature(format!("sequence_display {:?}", header.display), location);
            }),
            Some(3) => parse_quant_matrix_extension(unit)
                .map(|_| counts.feature("quant_matrix_extension", location)),
            Some(4) => parse_copyright_extension(unit)
                .map(|_| counts.feature("copyright_extension", location)),
            Some(7) => {
                counts.feature("picture_display_extension_context_not_checked", location);
                Ok(())
            }
            Some(8) => parse_picture_coding_extension(unit).map(|header| {
                counts.feature(
                    format!(
                        "picture_coding structure={:?} flags={:?}",
                        header.picture_structure, header.flags
                    ),
                    location,
                );
            }),
            identifier => {
                counts.finding(
                    format!("unhandled_video_extension {identifier:?}"),
                    location,
                );
                Ok(())
            }
        },
        0x01..=0xaf | 0xb7 => Ok(()),
        _ => {
            counts.finding(format!("unhandled_video_start_code {code:#x}"), location);
            Ok(())
        }
    };
    if let Err(error) = parsed {
        counts.finding(
            format!("video_header_rejection {}", error_kind(error)),
            location,
        );
    }
}
#[derive(Default)]
struct Streams {
    videos: BTreeMap<u8, Video>,
    subtitles: BTreeMap<u8, dvd_p4_playback::overlay::Assembly>,
}
impl Streams {
    fn packet(&mut self, event: Event<'_>, location: &mut Location, counts: &mut Counts) {
        match event {
            Event::Pack { .. } => counts.feature("pack", &location.text()),
            Event::Video {
                stream_id,
                pts_90khz,
                payload,
                ..
            } => {
                location.pts = pts_90khz;
                counts.feature(format!("video_stream {stream_id:#x}"), &location.text());
                self.videos
                    .entry(stream_id)
                    .or_default()
                    .push(payload, location, counts);
            }
            Event::Audio {
                stream_id,
                pts_90khz,
                ..
            } => {
                location.pts = pts_90khz;
                counts.feature(
                    format!("mpeg_audio_stream {stream_id:#x} body_not_decoded"),
                    &location.text(),
                );
            }
            Event::PrivateStream1 {
                pts_90khz, payload, ..
            } => {
                location.pts = pts_90khz;
                let Some(&stream) = payload.first() else {
                    counts.finding("empty_private_stream", &location.text());
                    return;
                };
                counts.feature(format!("private_stream {stream:#x}"), &location.text());
                match stream {
                    0x20..=0x3f => {
                        let result = self.subtitles.entry(stream).or_default().push(
                            pts_90khz,
                            &payload[1..],
                            |_, bytes| {
                                counts.feature(
                                    format!("spu_complete stream={stream:#x}"),
                                    &location.text(),
                                );
                                let result = dvd_p4_dvd_menu::spu::Unit::parse(&bytes)
                                    .and_then(|unit| unit.state(u64::MAX));
                                match result {
                                    Ok(state) => counts.feature(
                                        format!(
                                            "spu_state forced={} final_visible={}",
                                            state.forced, state.visible
                                        ),
                                        &location.text(),
                                    ),
                                    Err(error) => counts.finding(
                                        format!("spu_control_rejection {error:?}"),
                                        &location.text(),
                                    ),
                                }
                                Ok(())
                            },
                        );
                        if let Err(error) = result {
                            counts.finding(
                                format!("spu_assembly_rejection {error}"),
                                &location.text(),
                            );
                            self.subtitles.remove(&stream);
                        }
                    }
                    0xa0..=0xa7 => match dvd_p4_dvd_lpcm::PacketHeader::parse(payload) {
                        Ok(header) => counts
                            .feature(format!("lpcm_format {:?}", header.format), &location.text()),
                        Err(error) => counts
                            .finding(format!("lpcm_header_rejection {error:?}"), &location.text()),
                    },
                    0x80..=0x8f => {
                        if payload.len() < 4 {
                            counts.finding("short_private_audio_header", &location.text());
                        }
                    }
                    _ => counts.finding(
                        format!("unhandled_private_stream {stream:#x}"),
                        &location.text(),
                    ),
                }
            }
            Event::Skipped { stream_id, .. } => {
                counts.feature(format!("skipped_ps_unit {stream_id:#x}"), &location.text());
            }
            Event::End => counts.feature("program_end", &location.text()),
        }
    }
    fn sector(
        &mut self,
        bytes: &[u8],
        mut location: Location,
        expected_sector: u64,
        counts: &mut Counts,
        scratch: &mut [u8],
    ) {
        match dvd_p4_dvd_menu::nav::Nav::sector(bytes) {
            Ok(Some(nav)) => {
                counts.feature(
                    format!(
                        "nav interleaved={} highlights={}",
                        nav.interleave.is_some(),
                        nav.highlights.count
                    ),
                    &location.text(),
                );
                if u64::from(nav.sector) != expected_sector {
                    counts.finding(
                        "nav_address_mismatch",
                        &format!(
                            "{} nav_sector={} expected={expected_sector}",
                            location.text(),
                            nav.sector
                        ),
                    );
                }
                let highlights = nav.highlights;
                {
                    for (n, button) in highlights
                        .buttons
                        .iter()
                        .take(usize::from(highlights.count))
                        .enumerate()
                    {
                        super::inventory::command(
                            counts,
                            &format!("{} button={}", location.text(), n + 1),
                            button.command,
                        );
                    }
                }
            }
            Ok(None) => {}
            Err(error) => {
                let pci = &bytes[0x2d..0x400];
                let mode = u16::from_be_bytes([pci[0x6e], pci[0x6f]]);
                counts.finding(format!("nav_rejection {error:?} status={} btn_sn={} btn_ns={} groups={} types={:?}",
                    pci[0x61] & 3, pci[0x70], pci[0x71] & 63, mode >> 12 & 3,
                    [mode >> 8 & 7, mode >> 4 & 7, mode & 7]), &location.text());
            }
        }
        let mut parser = ProgramStreamParser::new(scratch);
        let mut at = 0;
        while at < bytes.len() {
            let progress = parser.push(&bytes[at..]);
            at += progress.consumed;
            match progress.status {
                Status::Event(event) => self.packet(event, &mut location, counts),
                Status::NeedInput => break,
                Status::Error(error) => {
                    counts.finding(format!("ps_sector_rejection {error:?}"), &location.text());
                    return;
                }
            }
        }
        if let Err(error) = parser.finish() {
            counts.finding(
                format!("ps_sector_end_rejection {error:?}"),
                &location.text(),
            );
        }
    }
}
#[allow(clippy::too_many_lines)] // Bounded read, retry, and coverage stages for one file.
pub(super) fn file(
    udf: &mut UdfReader<DvdBlockDevice>,
    vob: &Vob,
    budget: u64,
    output: &mut File,
) -> Result<(u64, bool)> {
    row(
        output,
        "begin",
        &vob.name,
        "syntax_scan",
        1,
        "new file scan attempt; replaces earlier partial file statistics",
    )?;
    let total = vob.file.information_length / 2048;
    let limit = total.min(budget);
    let mut counts = Counts::default();
    let mut streams = Streams::default();
    let mut input = vec![0; 32 * 2048];
    let mut scratch = vec![0; MAX_UNIT_BYTES];
    let mut block = 0;
    let mut read = 0;
    let mut failures = 0;
    let mut consecutive_failures = 0;
    let mut progress = Instant::now();
    while block < limit {
        let blocks = (limit - block).min(32);
        let data = &mut input[..usize::try_from(blocks)? * 2048];
        if udf
            .read_file_blocks(vob.file, u32::try_from(block)?, data)
            .is_err()
        {
            // One bounded single-sector retry localizes a batch failure.
            for offset in 0..blocks {
                let location = Location {
                    block: block + offset,
                    lba: u64::from(vob.file.first_lba.0) + block + offset,
                    ..Location::default()
                };
                let sector =
                    &mut data[usize::try_from(offset)? * 2048..usize::try_from(offset + 1)? * 2048];
                match udf.read_file_blocks(vob.file, u32::try_from(block + offset)?, sector) {
                    Ok(()) => {
                        read += 1;
                        consecutive_failures = 0;
                        streams.sector(
                            sector,
                            location,
                            vob.origin + block + offset,
                            &mut counts,
                            &mut scratch,
                        );
                    }
                    Err(error) => {
                        if matches!(&error, dvd_p4_udf::UdfError::Device(value) if value.to_string() == "DVD disc changed; reopen playback")
                        {
                            row(
                                output,
                                "fatal",
                                &vob.name,
                                "disc_generation_changed",
                                1,
                                &location.text(),
                            )?;
                            output.sync_data()?;
                            return Err("audit stopped: DVD generation changed; reopen and start a new report".into());
                        }
                        failures += 1;
                        consecutive_failures += 1;
                        counts.finding(format!("read_failure {error:?}"), &location.text());
                        streams = Streams::default();
                    }
                }
            }
        } else {
            read += blocks;
            consecutive_failures = 0;
            for (offset, sector) in data.as_chunks::<2048>().0.iter().enumerate() {
                let position = block + offset as u64;
                streams.sector(
                    sector,
                    Location {
                        block: position,
                        lba: u64::from(vob.file.first_lba.0) + position,
                        ..Location::default()
                    },
                    vob.origin + position,
                    &mut counts,
                    &mut scratch,
                );
            }
        }
        block += blocks;
        if consecutive_failures >= 32 {
            row(
                output,
                "limit",
                &vob.name,
                "consecutive_read_failure_limit",
                consecutive_failures,
                "remaining file sectors not read after 32 consecutive failures",
            )?;
            break;
        }
        if progress.elapsed() >= Duration::from_secs(10) {
            eprintln!(
                "audit {} scanned={block}/{total} read_failures={failures}",
                vob.name
            );
            progress = Instant::now();
        }
    }
    for video in streams.videos.values_mut() {
        video.finish(&mut counts);
    }
    for (stream, assembly) in &streams.subtitles {
        if assembly.finish().is_err() {
            counts.feature(
                format!("spu_partial_at_file_boundary stream={stream:#x}"),
                "file_end",
            );
        }
    }
    counts.write(output, &vob.name)?;
    row(
        output,
        "coverage",
        &vob.name,
        "vob_sectors",
        read,
        &format!(
            "attempted={block} expected={total} failed={failures} partial={}",
            block != total
        ),
    )?;
    let complete = block == total && failures == 0;
    if complete {
        row(
            output,
            "complete",
            &vob.name,
            "syntax_scan",
            read,
            "all significant sectors read; codec bodies not decoded",
        )?;
    }
    output.sync_data()?;
    Ok((block, complete))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn synthetic_extra_field_and_unknown_extension_are_both_reported() {
        let mut video = Video::default();
        let mut counts = Counts::default();
        video.push(
            include_bytes!("../../../../testdata/generated/captions/telecine.m2v"),
            &Location::default(),
            &mut counts,
        );
        video.finish(&mut counts);
        video.push(
            &[0, 0, 1, 0xb5, 0x90, 0, 0, 1, 0xb7],
            &Location::default(),
            &mut counts,
        );
        let path = std::env::temp_dir().join(format!("audit-counts-{}.tsv", std::process::id()));
        let mut out = File::create(&path).unwrap();
        counts.write(&mut out, "fixture").unwrap();
        drop(out);
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(text.contains("caption fields=5"));
        assert!(text.contains("unhandled_video_extension Some(9)"));
        assert!(!text.contains("caption_rejection"));
    }
}
