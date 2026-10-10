//! Bounded read-only DVD caption syntax check. No caption text or media is saved.
//! Sources: `docs/DVD_NAVIGATION.md`, caption wrapper input records.
#[cfg(target_os = "linux")]
#[path = "../../linux-scsi/examples/common/oracle.rs"]
mod oracle;
use dvd_p4_cea608::Packet;
use dvd_p4_host::drive::{DriveSpec, DriveTransport};
use dvd_p4_mmc::DvdMmcDevice;
use dvd_p4_mpeg_ps::{Event, MAX_UNIT_BYTES, ProgramStreamParser, Status};
use dvd_p4_mpeg2::{
    PictureStructure, StartCodeUnitAssembler, parse_picture_coding_extension,
    parse_sequence_extension, parse_sequence_header,
};
use dvd_p4_udf::UdfReader;
use std::{collections::BTreeMap, error::Error, ffi::OsStr, io};

fn failure(error: impl std::fmt::Debug) -> io::Error {
    io::Error::other(format!("caption diagnosis: {error:?}"))
}

fn open(device: &str) -> Result<UdfReader<DvdMmcDevice<DriveTransport>>, Box<dyn Error>> {
    let source = DriveSpec::parse(OsStr::new(device)).map_err(io::Error::other)?;
    let mut drive = DvdMmcDevice::probe(source.open()?).map_err(failure)?;
    drive
        .configure_css(
            &std::env::var("DVD_P4_CSS_TITLE_KEYS").unwrap_or_default(),
            std::env::var("DVD_P4_CSS_DISC_KEY").ok().as_deref(),
            std::env::var("DVD_P4_CSS_PLAYER_KEY").ok().as_deref(),
        )
        .map_err(failure)?;
    UdfReader::mount(drive).map_err(|error| failure(error).into())
}

fn scope(name: &str) -> io::Result<u8> {
    if name.contains('/')
        || !std::path::Path::new(name)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("VOB"))
    {
        return Err(io::Error::other("VOB_NAME must name one VIDEO_TS VOB file"));
    }
    if name == "VIDEO_TS.VOB" {
        return Ok(0);
    }
    name.strip_prefix("VTS_")
        .and_then(|tail| tail.get(..2))
        .and_then(|digits| digits.parse::<u8>().ok())
        .filter(|&number| number != 0 && number <= 99)
        .ok_or_else(|| io::Error::other("VOB_NAME must identify VMG or a VTS"))
}

// The output contains wrapper syntax and counts only. Pair bytes are excluded.
fn shape(bytes: &[u8]) -> String {
    if bytes.len() < 5 {
        return format!("short_wrapper length={}", bytes.len());
    }
    let frames = usize::from((bytes[4] >> 1) & 15);
    let count = (frames * 2).saturating_sub(usize::from(bytes[4] & 1));
    let end = 5 + count * 3;
    let first = usize::from(bytes[4] & 128 == 0);
    let mut tags = [0; 3];
    let mut wrong_order = 0;
    for (n, pair) in bytes[5..bytes.len().min(end)]
        .as_chunks::<3>()
        .0
        .iter()
        .enumerate()
    {
        tags[match pair[0] {
            0xff => 0,
            0xfe => 1,
            _ => 2,
        }] += 1;
        if pair[0] != if (first + n) % 2 == 0 { 0xff } else { 0xfe } {
            wrong_order += 1;
        }
    }
    let padding = bytes.get(end..).unwrap_or_default();
    let mut tagged_end = 5;
    while tagged_end + 3 <= bytes.len() && matches!(bytes[tagged_end], 0xff | 0xfe) {
        tagged_end += 3;
    }
    let prefix_count = (tagged_end - 5) / 3;
    let prefix_padding = &bytes[tagged_end..];
    let mut nonfiller = 0;
    let mut bad_parity = 0;
    for entry in bytes[5..tagged_end].as_chunks::<3>().0 {
        nonfiller += usize::from(entry[1..].iter().any(|byte| byte & 0x7f != 0));
        bad_parity += usize::from(entry[1..].iter().any(|byte| byte.count_ones() % 2 == 0));
    }
    let documented_pairs = usize::from((bytes[4] >> 1) & 31);
    let documented_fields = documented_pairs * 2 + usize::from(bytes[4] & 1);
    let status = match Packet::parse(bytes) {
        Ok(Some(_)) => "accepted".to_owned(),
        result => format!("{result:?}"),
    };
    format!(
        "header={:02x?} length={} legacy_frames={frames} legacy_truncated={} tags_ff={} tags_fe={} tags_other={} legacy_wrong_order={wrong_order} legacy_short={} legacy_padding={} legacy_nonzero_padding={} tagged_prefix={prefix_count} prefix_padding={} nonzero_prefix_padding={} nonfiller={nonfiller} bad_parity={bad_parity} documented_pairs={documented_pairs} documented_fields={documented_fields} count_matches={} status={status}",
        &bytes[..5],
        bytes.len(),
        bytes[4] & 1,
        tags[0],
        tags[1],
        tags[2],
        bytes.len() < end,
        padding.len(),
        padding.iter().filter(|&&b| b != 0).count(),
        prefix_padding.len(),
        prefix_padding.iter().filter(|&&b| b != 0).count(),
        prefix_count == documented_fields,
    )
}

fn probe_binary(binary: &OsStr, data: &[u8]) -> io::Result<()> {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let mut child = Command::new(binary)
        .args([
            "-v",
            "error",
            "-f",
            "mpeg",
            "-i",
            "pipe:0",
            "-select_streams",
            "v:0",
            "-show_frames",
            "-show_streams",
            "-show_entries",
            "frame=pict_type,repeat_pict:frame_side_data=side_data_type:stream=closed_captions",
            "-of",
            "json",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("oracle stdin absent"))?;
    let result = std::thread::scope(|scope| {
        let writer = scope.spawn(move || input.write_all(data));
        let output = child.wait_with_output();
        writer
            .join()
            .map_err(|_| io::Error::other("oracle writer panicked"))??;
        output
    })?;
    let output = String::from_utf8(result.stdout).map_err(io::Error::other)?;
    let mut side_types = BTreeMap::<&str, usize>::new();
    for line in output
        .lines()
        .filter(|line| line.contains("\"side_data_type\""))
    {
        *side_types.entry(line.trim()).or_default() += 1;
    }
    println!(
        "ffprobe status={} frames={} repeated_pictures={} closed_captions={} side_types={side_types:?} diagnostic_bytes={}",
        result.status,
        output.matches("\"pict_type\"").count(),
        output.matches("\"repeat_pict\": 1").count(),
        output.contains("\"closed_captions\": 1"),
        result.stderr.len()
    );
    Ok(())
}

#[derive(Default)]
struct Scan {
    shapes: BTreeMap<String, (usize, u64)>,
    rates: BTreeMap<String, usize>,
    pictures: BTreeMap<String, usize>,
    progressive_sequence: Option<bool>,
    group: Option<Group>,
    complete_groups: BTreeMap<(usize, Option<usize>, Option<usize>), usize>,
}
#[derive(Debug)]
struct Group {
    pictures: usize,
    display_fields: Option<usize>,
    caption_fields: Option<usize>,
}
impl Scan {
    fn unit(&mut self, unit: dvd_p4_mpeg2::StartCodeUnit<'_>) {
        match unit.start_code.code {
            0xb8 => {
                if let Some(group) = self.group.take() {
                    *self
                        .complete_groups
                        .entry((group.pictures, group.display_fields, group.caption_fields))
                        .or_default() += 1;
                }
                self.group = Some(Group {
                    pictures: 0,
                    display_fields: Some(0),
                    caption_fields: None,
                });
            }
            0xb3 => {
                let rate = parse_sequence_header(unit).map(|h| h.frame_rate);
                *self.rates.entry(format!("{rate:?}")).or_default() += 1;
            }
            0xb5 if unit.payload.first().is_some_and(|b| b >> 4 == 8) => {
                let picture = parse_picture_coding_extension(unit).map(|p| {
                    (
                        p.picture_structure,
                        p.flags.repeat_first_field(),
                        p.flags.top_field_first(),
                        p.flags.progressive_frame(),
                    )
                });
                if let Some(group) = &mut self.group {
                    group.pictures += 1;
                    group.display_fields = group.display_fields.and_then(|fields| {
                        let (structure, repeat, _, _) = picture.ok()?;
                        // H.262 §§6.3.12 and 7.12; interlaced frame-picture cadence.
                        (self.progressive_sequence == Some(false)
                            && structure == PictureStructure::Frame)
                            .then_some(fields + 2 + usize::from(repeat))
                    });
                }
                *self.pictures.entry(format!("{picture:?}")).or_default() += 1;
            }
            0xb5 if unit.payload.first().is_some_and(|b| b >> 4 == 1) => {
                self.progressive_sequence = parse_sequence_extension(unit)
                    .ok()
                    .map(|extension| extension.progressive_sequence);
            }
            0xb2 if unit.payload.starts_with(b"CC") => {
                if let Some(group) = &mut self.group
                    && let Some(&flags) = unit.payload.get(4)
                {
                    group.caption_fields =
                        Some(usize::from((flags >> 1) & 31) * 2 + usize::from(flags & 1));
                }
                let entry = self
                    .shapes
                    .entry(shape(unit.payload))
                    .or_insert((0, unit.start_code.prefix_offset));
                entry.0 += 1;
            }
            _ => (),
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() != 4 {
        return Err(io::Error::other(
            "usage: caption_diagnose DEVICE VOB_NAME FIRST_FILE_BLOCK BLOCKS",
        )
        .into());
    }
    let name = &args[1];
    let scope = scope(name)?;
    let first: u32 = args[2].parse()?;
    let count: u32 = args[3].parse()?;
    if count == 0 || count > 8192 {
        return Err(io::Error::other("BLOCKS must be 1..8192").into());
    }
    let mut volume = open(&args[0])?;
    let file = volume.find(&["VIDEO_TS", name]).map_err(failure)?;
    let end = first
        .checked_add(count)
        .filter(|&end| end <= file.extent_blocks())
        .ok_or_else(|| io::Error::other("scan exceeds VOB extent"))?;
    let lba = u64::from(file.first_lba.0);
    volume
        .device_mut()
        .set_css_scope(scope, &[(lba, lba + u64::from(file.extent_blocks()))])
        .map_err(failure)?;
    #[cfg(target_os = "linux")]
    let reference = std::env::var_os("DVD_P4_CSS_ORACLE_LIB")
        .map(|library| {
            if std::env::var("DVDCSS_CACHE").as_deref() != Ok("off") {
                return Err(io::Error::other(
                    "set DVDCSS_CACHE=off for the binary oracle",
                ));
            }
            oracle::Oracle::open(&library, OsStr::new(&args[0]))
        })
        .transpose()?;
    let mut scratch = vec![0; MAX_UNIT_BYTES];
    let mut parser = ProgramStreamParser::new(&mut scratch);
    let mut units = StartCodeUnitAssembler::new(MAX_UNIT_BYTES);
    let mut buffer = vec![0; 32 * 2048];
    let binary = std::env::var_os("DVD_P4_DVD_FFPROBE");
    let mut oracle_input = Vec::new();
    let mut scan = Scan::default();
    let mut video_packets = 0;
    let mut offset = first;
    while offset < end {
        let blocks = (end - offset).min(32);
        let bytes = &mut buffer[..blocks as usize * 2048];
        volume
            .read_file_blocks(file, offset, bytes)
            .map_err(failure)?;
        if binary.is_some() {
            oracle_input.extend_from_slice(bytes);
        }
        #[cfg(target_os = "linux")]
        if let Some(reference) = &reference {
            reference.compare(lba + u64::from(offset), bytes)?;
        }
        let mut remaining = &bytes[..];
        while !remaining.is_empty() {
            let progress = parser.push(remaining);
            remaining = &remaining[progress.consumed..];
            match progress.status {
                Status::Error(error) => return Err(failure(error).into()),
                Status::Event(Event::Video { payload, .. }) => {
                    video_packets += 1;
                    units
                        .push_selected(
                            payload,
                            |code| matches!(code, 0xb2 | 0xb3 | 0xb5 | 0xb8),
                            |unit| scan.unit(unit),
                        )
                        .map_err(failure)?;
                }
                _ => (),
            }
        }
        offset += blocks;
    }
    println!(
        "file={name} first={first} blocks={count} video_packets={video_packets} sequence_rates={:?} picture_flags_structure_repeat_top_progressive={:?}",
        scan.rates, scan.pictures
    );
    println!(
        "complete_gops_picture_field_caption_counts={:?} final_unclosed_gop={:?}",
        scan.complete_groups, scan.group
    );
    #[cfg(target_os = "linux")]
    println!("binary_css_oracle_checked={}", reference.is_some());
    for (shape, (count, offset)) in scan.shapes {
        println!("packets={count} first_es_offset={offset} {shape}");
    }
    if let Some(binary) = binary {
        probe_binary(&binary, &oracle_input)?;
    }
    Ok(())
}
