//! Headless DVD route playback for decoder and navigation checks.
use std::{error::Error, io, time::Instant};

use crate::{
    dvd_audio::AudioOutput,
    dvd_decode::{self, Observer, Options},
    dvd_navigation::Navigator,
    dvd_overlay::{Assembly, Overlays},
};
use dvd_p4_dvd_menu::{nav::Nav, vm::Action};
use dvd_p4_host::{HostDecodedFrame, write_visible_frame};
use dvd_p4_mpeg2::VideoFormat;
use dvd_p4_playback::video_format;
use dvd_p4_player_core::VideoTimestamp;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[allow(clippy::cast_precision_loss)] // DVD route duration is far below 2^53 PTS ticks.
fn media_seconds(ticks: u64) -> f64 {
    ticks as f64 / 90_000.0
}

struct NullOutput {
    assembly: Assembly,
    overlays: Overlays,
    captions: dvd_p4_cea608::Decoder,
    caption_fields: u64,
    caption_resets: u64,
    caption_visible_frames: u64,
    palette: [u32; 16],
    subpicture: Option<u8>,
    size: Option<(u16, u16)>,
    pixels: Vec<u8>,
    codes: Vec<u8>,
    frames: u64,
    audio_frames: u64,
    audio_frame_bytes: usize,
    nav_packs: u64,
    spu_units: u64,
    overlay_changes: u64,
    limit_seconds: Option<u32>,
    first_pts: Option<u64>,
    last_media_ticks: u64,
    decode_started: Instant,
    window_started: Instant,
    window_start_ticks: u64,
    next_window_ticks: u64,
    window_headroom: Vec<f64>,
    limit_reached: bool,
}

impl NullOutput {
    fn record_window(&mut self, media_ticks: u64, now: Instant) {
        if media_ticks < self.next_window_ticks {
            return;
        }
        let window_media_seconds = media_seconds(media_ticks - self.window_start_ticks);
        let wall_seconds = now.duration_since(self.window_started).as_secs_f64();
        let headroom = (1.0 - wall_seconds / window_media_seconds) * 100.0;
        eprintln!(
            "null window media_start={:.3} media_end={:.3} wall_seconds={wall_seconds:.3} speed_x={:.3} headroom_percent={headroom:.2}",
            media_seconds(self.window_start_ticks),
            media_seconds(media_ticks),
            window_media_seconds / wall_seconds,
        );
        self.window_headroom.push(headroom);
        self.window_start_ticks = media_ticks;
        self.window_started = now;
        self.next_window_ticks = self.next_window_ticks.saturating_add(30 * 90_000);
    }
}

impl Observer for NullOutput {
    fn reset_captions(&mut self) {
        self.caption_resets += 1;
        self.captions = dvd_p4_cea608::Decoder::default();
    }
    fn captions(&mut self, fields: &[dvd_p4_cea608::Field]) {
        for field in fields {
            self.caption_fields += 1;
            self.captions.push(usize::from(field.index), field.pair);
        }
    }

    fn nav(&mut self, nav: Nav) -> io::Result<()> {
        self.nav_packs += 1;
        self.overlays.nav.push_back(nav);
        Ok(())
    }

    fn subpicture(&mut self, pts: Option<u64>, payload: &[u8]) -> io::Result<()> {
        if self
            .subpicture
            .is_some_and(|stream| payload.first() == Some(&(0x20 + stream)))
        {
            let overlays = &mut self.overlays;
            let count = &mut self.spu_units;
            self.assembly.push(pts, &payload[1..], |time, bytes| {
                overlays.spu.push_back((time, bytes));
                *count += 1;
                Ok(())
            })?;
        }
        Ok(())
    }

    fn format(&mut self, format: VideoFormat) -> io::Result<()> {
        let config = video_format::video_config(1, format).map_err(io::Error::other)?;
        self.size = Some((config.width, config.height));
        self.pixels.resize(
            usize::from(config.width) * usize::from(config.height) * 4,
            0,
        );
        self.codes.resize(720 * 576, 0);
        Ok(())
    }

    fn video(
        &mut self,
        frame: HostDecodedFrame,
        pts: VideoTimestamp,
        _chapter: u16,
    ) -> io::Result<()> {
        let size = self
            .size
            .ok_or_else(|| io::Error::other("frame before format"))?;
        write_visible_frame(&mut io::sink(), frame.layout, frame.frame.as_ref())?;
        if self
            .captions
            .screens()
            .iter()
            .flatten()
            .any(|cell| cell.glyph != '\0')
        {
            self.caption_visible_frames += 1;
        }
        self.overlays.update(pts.pts_90khz, 1);
        if self.overlays.render_into(
            pts.pts_90khz,
            size,
            &self.palette,
            false,
            true,
            &mut self.pixels,
            &mut self.codes,
        )? {
            self.overlay_changes += 1;
        }
        self.frames += 1;
        let first_pts = *self.first_pts.get_or_insert(pts.pts_90khz);
        let media_ticks = pts
            .pts_90khz
            .saturating_add(u64::from(pts.duration_90khz))
            .saturating_sub(first_pts);
        self.last_media_ticks = media_ticks;
        self.record_window(media_ticks, Instant::now());
        if self.frames.is_multiple_of(500) {
            eprintln!(
                "null progress frames={} audio_frames={} nav_packs={} spu_units={}",
                self.frames, self.audio_frames, self.nav_packs, self.spu_units
            );
        }
        if self
            .limit_seconds
            .is_some_and(|seconds| media_ticks >= u64::from(seconds) * 90_000)
        {
            self.limit_reached = true;
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "null media duration reached",
            ));
        }
        Ok(())
    }

    fn audio(&mut self, output: AudioOutput, samples: &[u8]) -> io::Result<()> {
        if samples.len() != output.sample_frames * self.audio_frame_bytes {
            return Err(io::Error::other("decoded audio length mismatch"));
        }
        self.audio_frames += output.sample_frames as u64;
        Ok(())
    }
}

pub(crate) fn run(options: &Options, seconds: Option<u32>) -> Result<()> {
    let started = Instant::now();
    let (mut navigation, mut udf) = Navigator::open_source_with_progress(&options.source, |_| {})?;
    let route = if options.first_play {
        navigation.start()?
    } else {
        navigation.machine.system[1] = options.audio - 1;
        navigation.title(false, u8::try_from(options.title)?, options.chapter)?;
        navigation.follow(Action::Continue, true)?
    };
    let Some(route) = route else {
        println!(
            "null route=none elapsed_seconds={:.3}",
            started.elapsed().as_secs_f64()
        );
        return Ok(());
    };
    println!(
        "null route={:?} title={} chapter={} audio={} subpicture={:?}",
        route.position.domain,
        route.position.title,
        route.position.chapter,
        options.audio,
        route.subpicture
    );
    let decode_started = Instant::now();
    let mut output = NullOutput {
        assembly: Assembly::default(),
        overlays: Overlays::default(),
        captions: dvd_p4_cea608::Decoder::default(),
        caption_fields: 0,
        caption_resets: 0,
        caption_visible_frames: 0,
        palette: route.palette,
        subpicture: route.subpicture,
        size: None,
        pixels: Vec::new(),
        codes: Vec::new(),
        frames: 0,
        audio_frames: 0,
        audio_frame_bytes: route
            .audio
            .and_then(|stream| stream.lpcm)
            .map_or(4, |format| if format.bits_per_sample == 16 { 4 } else { 6 }),
        nav_packs: 0,
        spu_units: 0,
        overlay_changes: 0,
        limit_seconds: seconds,
        first_pts: None,
        last_media_ticks: 0,
        decode_started,
        window_started: decode_started,
        window_start_ticks: 0,
        next_window_ticks: 30 * 90_000,
        window_headroom: Vec::new(),
        limit_reached: false,
    };
    let mut cache = crate::dvd_seek::Cache::for_live_playback();
    let result = dvd_decode::decode_route_cached_udf(&mut udf, &route, &mut output, &mut cache);
    if !output.limit_reached {
        result?;
        output.assembly.finish()?;
    }
    if seconds.is_some() && !output.limit_reached {
        return Err("null route ended before the requested media duration".into());
    }
    if output.last_media_ticks == 0 {
        return Err("null route has no decoded video duration".into());
    }
    let media_seconds = media_seconds(output.last_media_ticks);
    let decode_seconds = output.decode_started.elapsed().as_secs_f64();
    println!(
        "null captions fields={} resets={} visible_frames={}",
        output.caption_fields, output.caption_resets, output.caption_visible_frames
    );
    let headroom = (1.0 - decode_seconds / media_seconds) * 100.0;
    let worst_window = output
        .window_headroom
        .iter()
        .copied()
        .reduce(f64::min)
        .unwrap_or(headroom);
    println!(
        "null complete frames={} audio_frames={} nav_packs={} spu_units={} overlay_changes={} media_seconds={media_seconds:.3} decode_seconds={decode_seconds:.3} speed_x={:.3} headroom_percent={headroom:.2} worst_30s_headroom_percent={worst_window:.2} windows={} elapsed_seconds={:.3}",
        output.frames,
        output.audio_frames,
        output.nav_packs,
        output.spu_units,
        output.overlay_changes,
        media_seconds / decode_seconds,
        output.window_headroom.len(),
        started.elapsed().as_secs_f64()
    );
    Ok(())
}
