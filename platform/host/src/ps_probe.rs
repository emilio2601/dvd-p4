use std::error::Error;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use dvd_p4_mpeg_ps::{Event, MAX_UNIT_BYTES, ProgramStreamParser, Status};

pub(crate) fn inspect(path: &Path) -> Result<(), Box<dyn Error>> {
    let mut file = File::open(path)?;
    let mut unit = vec![0; MAX_UNIT_BYTES];
    let mut parser = ProgramStreamParser::new(&mut unit);
    let mut input = [0_u8; 16 * 1_024];
    let mut packs = 0_u64;
    let mut video_packets = 0_u64;
    let mut private_packets = 0_u64;
    let mut skipped = 0_u64;
    let mut video_bytes = 0_u64;
    let mut video_digest = 0xcbf2_9ce4_8422_2325_u64;
    let mut first_video_pts = None;
    let mut first_private_pts = None;

    loop {
        let read = file.read(&mut input)?;
        if read == 0 {
            break;
        }
        let mut offset = 0_usize;
        while offset < read {
            let progress = parser.push(&input[offset..read]);
            offset += progress.consumed;
            match progress.status {
                Status::NeedInput => break,
                Status::Event(Event::Pack { .. }) => packs += 1,
                Status::Event(Event::Video {
                    pts_90khz, payload, ..
                }) => {
                    video_packets += 1;
                    video_bytes += u64::try_from(payload.len())?;
                    for &byte in payload {
                        video_digest =
                            (video_digest ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
                    }
                    if first_video_pts.is_none() {
                        first_video_pts = pts_90khz;
                    }
                }
                Status::Event(Event::PrivateStream1 { pts_90khz, .. }) => {
                    private_packets += 1;
                    if first_private_pts.is_none() {
                        first_private_pts = pts_90khz;
                    }
                }
                Status::Event(Event::Skipped { .. } | Event::Audio { .. }) => skipped += 1,
                Status::Event(Event::End) => {}
                Status::Error(error) => return Err(parse_error(error).into()),
            }
        }
    }
    parser.finish().map_err(parse_error)?;
    println!("packs={packs}");
    println!("video_packets={video_packets}");
    println!("private_stream_1_packets={private_packets}");
    println!("skipped_units={skipped}");
    println!("video_bytes={video_bytes}");
    println!("video_fnv1a64={video_digest:#018x}");
    println!("first_video_pts={first_video_pts:?}");
    println!("first_private_pts={first_private_pts:?}");
    Ok(())
}

fn parse_error(error: dvd_p4_mpeg_ps::ParseError) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("MPEG Program Stream error: {error:?}"),
    )
}
