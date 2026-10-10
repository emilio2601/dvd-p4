//! Bounded cell-prefix decode checks through the production route decoder.
use super::{Counts, DvdBlockDevice, Result, inventory::Inventory, report::row};
use crate::{
    dvd_decode::{self, Observer},
    dvd_seek::Cache,
};
use dvd_p4_dvd_ifo::{TitleSet, VideoManager};
use dvd_p4_host::HostDecodedFrame;
use dvd_p4_playback::navigation::{Domain, Navigator, Position, Route};
use dvd_p4_player_core::VideoTimestamp;
use dvd_p4_udf::UdfReader;
use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, Write},
    time::{Duration, Instant},
};

struct Probe {
    maximum: u64,
    frames: u64,
    pcm_bytes: u64,
    caption_fields: u64,
    caption_resets: u64,
    limit: bool,
    deadline: Instant,
}
impl Observer for Probe {
    fn poll(&mut self) -> io::Result<()> {
        if Instant::now() > self.deadline {
            return Err(io::Error::other("audit cell probe deadline"));
        }
        Ok(())
    }
    fn reset_captions(&mut self) {
        self.caption_resets += 1;
    }
    fn captions(&mut self, fields: &[dvd_p4_cea608::Field]) {
        self.caption_fields += fields.len() as u64;
    }
    fn audio(&mut self, _: crate::dvd_audio::AudioOutput, bytes: &[u8]) -> io::Result<()> {
        self.pcm_bytes += bytes.len() as u64;
        Ok(())
    }
    fn video(&mut self, _: HostDecodedFrame, _: VideoTimestamp, _: u16) -> io::Result<()> {
        self.frames += 1;
        if self.frames >= self.maximum {
            self.limit = true;
            return Err(io::Error::other("audit intentional frame limit"));
        }
        Ok(())
    }
}
fn navigator(inventory: &Inventory) -> Result<Navigator<&[u8]>> {
    Navigator::from_metadata(
        &inventory.manager[..],
        inventory.sets.iter().map(Vec::as_slice).collect(),
        32 * 1024 * 1024,
    )
}
fn add_cells(
    nav: &mut Navigator<&[u8]>,
    cells: u8,
    counts: &mut Counts,
    jobs: &mut Vec<Route>,
    seen: &mut BTreeSet<String>,
) {
    for first in 1..=cells {
        nav.position.first_cell = first;
        match nav.route() {
            Ok(mut route) => {
                route.cells.truncate(1);
                route.stop_after = true;
                let cell = route.cells[0];
                let key = format!(
                    "{:?} vob={} cell={} sectors={}..={} audio={:?} subpicture={:?}",
                    route.position.domain,
                    cell.vob_id,
                    cell.cell_id,
                    cell.first_sector.0,
                    cell.last_sector.0,
                    route.audio,
                    route.subpicture
                );
                if seen.insert(key.clone()) {
                    if jobs.len() < 4096 {
                        jobs.push(route);
                    } else {
                        counts.finding("decode_job_limit", &key);
                    }
                }
            }
            Err(error) => counts.finding(
                format!("route_rejection {error}"),
                &format!(
                    "{:?} pgc={} cell={first}",
                    nav.position.domain, nav.position.pgc
                ),
            ),
        }
    }
}
#[allow(clippy::too_many_lines)] // Enumerate title, menu, and first-play cases with shared deduplication.
pub(super) fn jobs(inventory: &Inventory, counts: &mut Counts) -> Result<Vec<Route>> {
    let vm = VideoManager::parse(&inventory.manager).map_err(super::invalid)?;
    let mut jobs = Vec::new();
    let mut seen = BTreeSet::new();
    // Every PGC referenced by a title, every cell start, every mapped audio track.
    for title in 1..=vm.title_count() {
        let entry = vm.title(title).map_err(super::invalid)?;
        let set = TitleSet::parse(&inventory.sets[usize::from(entry.title_set - 1)])
            .map_err(super::invalid)?;
        let mut chains = BTreeSet::new();
        for chapter in 1..=entry.chapters {
            chains.insert(
                set.chapter(u16::from(entry.title_in_set), chapter)
                    .map_err(super::invalid)?
                    .pgc,
            );
        }
        for chain in chains {
            let pgc = set.pgc(chain).map_err(super::invalid)?;
            for track in 1..=super::inventory::audio_count(
                &inventory.sets[usize::from(entry.title_set - 1)],
                false,
            )?
            .max(1)
            {
                match set.audio(false, pgc, track) {
                    Ok(None) if track != 1 => continue,
                    Err(error) => {
                        counts.finding(
                            format!("route_audio_rejection {error:?}"),
                            &format!("title={title} pgc={chain} track={track}"),
                        );
                        continue;
                    }
                    _ => {}
                }
                let mut nav = navigator(inventory)?;
                nav.position = Position {
                    domain: Domain::Title(entry.title_set),
                    pgc: chain,
                    first_cell: 1,
                    title,
                    chapter: 1,
                };
                nav.machine.system[1] = track - 1;
                add_cells(&mut nav, pgc.cell_count(), counts, &mut jobs, &mut seen);
            }
        }
    }
    // Every menu language and PGC, including routes normal first-play does not visit.
    for scope in 0..=vm.title_set_count() {
        let tables = if scope == 0 {
            vm.menus()
        } else {
            TitleSet::parse(&inventory.sets[usize::from(scope - 1)])
                .map_err(super::invalid)?
                .menus()
        }
        .map_err(super::invalid)?;
        if let Some(menus) = tables {
            for language in 1..=menus.language_count() {
                let language = menus.language(language).map_err(super::invalid)?;
                for chain in 1..=language.pgc_count() {
                    let mut nav = navigator(inventory)?;
                    nav.machine.system[0] = u16::from_be_bytes(language.code);
                    nav.position = Position {
                        domain: if scope == 0 {
                            Domain::Manager
                        } else {
                            Domain::Menu(u8::try_from(scope)?)
                        },
                        pgc: chain,
                        first_cell: 1,
                        title: 0,
                        chapter: 0,
                    };
                    add_cells(
                        &mut nav,
                        language.pgc(chain).map_err(super::invalid)?.cell_count(),
                        counts,
                        &mut jobs,
                        &mut seen,
                    );
                }
            }
        }
    }
    // First-play completion is bounded, and an authored wait is a normal stop.
    for seed in [1, 2, 3, 4] {
        let mut nav = navigator(inventory)?;
        nav.machine.seed_random(seed);
        let mut visited = BTreeSet::new();
        let mut route = nav.start();
        for step in 0..64 {
            match route {
                Ok(Some(ref current)) => {
                    let key = format!(
                        "{:?} regs={:?}/{:?}",
                        current.position, nav.machine.general, nav.machine.system
                    );
                    if !visited.insert(key) {
                        counts.feature(
                            "first_play_loop_detected",
                            &format!("seed={seed} step={step}"),
                        );
                        break;
                    }
                    if nav.still(current)? == 255 {
                        counts.feature(
                            "first_play_waits_for_input",
                            &format!("seed={seed} {:?}", current.position),
                        );
                        break;
                    }
                    route = nav.end(current);
                    if step == 63 {
                        counts.feature("first_play_step_limit", &format!("seed={seed}"));
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    counts.finding(
                        format!("first_play_navigation_rejection {error}"),
                        &format!("seed={seed} step={step}"),
                    );
                    break;
                }
            }
        }
    }
    Ok(jobs)
}
pub(super) fn run(
    udf: &mut UdfReader<DvdBlockDevice>,
    inventory: &Inventory,
    frames: u64,
    total_budget: u64,
    output: &mut File,
) -> Result<()> {
    let mut counts = Counts::default();
    let jobs = jobs(inventory, &mut counts)?;
    let mut decoded = 0;
    let mut checked = 0;
    let deadline = Instant::now() + Duration::from_mins(30);
    for (number, route) in jobs.iter().enumerate() {
        if decoded >= total_budget || Instant::now() >= deadline {
            break;
        }
        let cell = route.cells[0];
        let context = format!(
            "{:?} title={} pgc={} vob={} cell={} sectors={}..={} audio={:?}",
            route.position.domain,
            route.position.title,
            route.position.pgc,
            cell.vob_id,
            cell.cell_id,
            cell.first_sector.0,
            cell.last_sector.0,
            route.audio
        );
        eprintln!("audit decode {}/{} {context}", number + 1, jobs.len());
        let mut observer = Probe {
            maximum: frames.min(total_budget - decoded),
            frames: 0,
            pcm_bytes: 0,
            caption_fields: 0,
            caption_resets: 0,
            limit: false,
            deadline: Instant::now() + Duration::from_secs(120),
        };
        let result =
            dvd_decode::decode_route_cached_udf(udf, route, &mut observer, &mut Cache::default());
        decoded += observer.frames;
        checked += 1;
        let failed = result.is_err() && !observer.limit;
        if let Err(error) = result
            && !observer.limit
        {
            counts.finding(format!("decode_rejection {error}"), &context);
        }
        if observer.caption_resets != 0 {
            counts.finding("decode_caption_reset", &context);
        }
        row(
            output,
            "decode",
            &context,
            if failed {
                "failed"
            } else if observer.limit {
                "bounded_prefix"
            } else {
                "complete_cell"
            },
            observer.frames,
            &format!(
                "pcm_bytes={} caption_fields={} caption_resets={}",
                observer.pcm_bytes, observer.caption_fields, observer.caption_resets
            ),
        )?;
        output.flush()?;
    }
    counts.write(output, "decode")?;
    row(
        output,
        "coverage",
        "decode",
        "cell_audio_jobs",
        checked,
        &format!(
            "expected={} frames={decoded} per_job_limit={frames} total_frame_budget={total_budget} wall_time_limit_seconds=1800; prefix only; other angles, all interactive states, exact seeks and output timing untested",
            jobs.len()
        ),
    )?;
    Ok(())
}
