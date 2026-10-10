//! Bounded forward/seek picture comparisons. Digests stay in transient memory.
use super::{Counts, DvdBlockDevice, Result, inventory::Inventory, report::row};
use crate::{
    dvd_decode::{self, Observer},
    dvd_seek::Cache,
};
use dvd_p4_host::{HostDecodedFrame, write_visible_frame};
use dvd_p4_playback::navigation::Domain;
use dvd_p4_player_core::VideoTimestamp;
use dvd_p4_udf::UdfReader;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, Write},
    time::{Duration, Instant},
};

struct Sink(Sha256);
impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
struct Capture {
    target: Option<u64>,
    ready: Option<u64>,
    maximum: usize,
    pictures: BTreeMap<u64, [u8; 32]>,
    limit: bool,
    deadline: Instant,
    resets: u64,
}
impl Capture {
    fn new(target: Option<u64>, maximum: usize) -> Self {
        Self {
            target,
            ready: None,
            maximum,
            pictures: BTreeMap::new(),
            limit: false,
            deadline: Instant::now() + Duration::from_secs(120),
            resets: 0,
        }
    }
}
impl Observer for Capture {
    fn seek_target(&self) -> Option<u64> {
        self.target
    }
    fn seek_ready(&mut self, tick: u64) -> io::Result<()> {
        self.ready = Some(tick);
        Ok(())
    }
    fn poll(&mut self) -> io::Result<()> {
        if Instant::now() > self.deadline {
            return Err(io::Error::other("audit seek deadline"));
        }
        Ok(())
    }
    fn reset_captions(&mut self) {
        self.resets += 1;
    }
    fn video(&mut self, frame: HostDecodedFrame, pts: VideoTimestamp, _: u16) -> io::Result<()> {
        let tick = pts.pts_90khz * 8;
        if self
            .target
            .is_some_and(|target| tick < self.ready.unwrap_or(target))
        {
            return Ok(());
        }
        let mut sink = Sink(Sha256::new());
        write_visible_frame(&mut sink, frame.layout, frame.frame.as_ref())?;
        self.pictures.insert(tick, sink.0.finalize().into());
        if self.pictures.len() >= self.maximum {
            self.limit = true;
            return Err(io::Error::other("audit intentional picture limit"));
        }
        Ok(())
    }
}
fn compare(
    output: &mut File,
    counts: &mut Counts,
    context: &str,
    forward: &Capture,
    seek: &Capture,
    result: Result<()>,
) -> Result<()> {
    let target = seek.target.expect("comparison has a seek target");
    let mut mismatch = 0;
    for (tick, digest) in &seek.pictures {
        if forward.pictures.get(tick) != Some(digest) {
            mismatch += 1;
        }
    }
    let failed = result.is_err() && !seek.limit;
    if let Err(error) = result
        && !seek.limit
    {
        counts.finding(format!("seek_decode_rejection {error}"), context);
    }
    if mismatch != 0 || seek.pictures.is_empty() || seek.ready.is_none() {
        counts.finding("seek_picture_comparison_failed", context);
    }
    if seek.resets != 0 {
        counts.finding("seek_caption_reset", context);
    }
    row(
        output,
        "seek",
        context,
        if failed || mismatch != 0 || seek.pictures.is_empty() || seek.ready.is_none() {
            "failed"
        } else {
            "matched"
        },
        seek.pictures.len() as u64,
        &format!(
            "target_720khz={target} ready_720khz={:?} mismatched_pictures={mismatch} caption_resets={}; transient forward/seek digests compared; no media or digests saved",
            seek.ready, seek.resets
        ),
    )?;
    output.flush()?;
    Ok(())
}
pub(super) fn run(
    udf: &mut UdfReader<DvdBlockDevice>,
    inventory: &Inventory,
    output: &mut File,
) -> Result<()> {
    let mut counts = Counts::default();
    let jobs = super::decode::jobs(inventory, &mut counts)?;
    let mut sets_checked = BTreeSet::new();
    let mut checked = 0;
    let deadline = Instant::now() + Duration::from_mins(10);
    for route in jobs
        .iter()
        .filter(|route| matches!(route.position.domain, Domain::Title(_)))
    {
        if Instant::now() >= deadline {
            counts.feature(
                "seek_phase_time_limit",
                "600 seconds; remaining title sets untested",
            );
            break;
        }
        let Domain::Title(set) = route.position.domain else {
            unreachable!()
        };
        if !sets_checked.insert(set) {
            continue;
        }
        if sets_checked.len() > 16 {
            counts.feature("seek_title_set_limit", "at most sixteen title sets");
            break;
        }
        let context = format!(
            "title_set={set} pgc={} cell={}",
            route.position.pgc, route.cells[0].cell_id
        );
        eprintln!("audit seek {context}");
        let mut forward = Capture::new(None, 60);
        forward.deadline = forward.deadline.min(deadline);
        let result =
            dvd_decode::decode_route_cached_udf(udf, route, &mut forward, &mut Cache::default());
        if let Err(error) = result
            && !forward.limit
        {
            counts.finding(format!("seek_reference_rejection {error}"), &context);
            continue;
        }
        let Some(&first) = forward.pictures.keys().next() else {
            continue;
        };
        let last = *forward
            .pictures
            .keys()
            .next_back()
            .expect("nonempty reference");
        let mut cache = Cache::default();
        for offset in [360_000, 450_000] {
            let target = first + offset;
            if target + 360_000 > last {
                counts.feature("seek_reference_too_short", &context);
                continue;
            }
            let mut seek = Capture::new(Some(target), 12);
            seek.deadline = seek.deadline.min(deadline);
            let result = dvd_decode::decode_route_cached_udf(udf, route, &mut seek, &mut cache);
            checked += 1;
            compare(output, &mut counts, &context, &forward, &seek, result)?;
        }
    }
    counts.write(output, "seek")?;
    row(
        output,
        "coverage",
        "seek",
        "picture_comparisons",
        checked,
        "first selected cell/audio route per title set; two near-start targets; first cold cache, then warm cache; arbitrary seeks, caption display state, subtitle pixels, and output timing untested",
    )?;
    Ok(())
}
