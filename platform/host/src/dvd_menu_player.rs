//! Menu event-loop behavior; decoding stays on the existing bounded worker.
use super::{
    Arc, AudioTimeline, Duration, Instant, Key, NamedKey, Overlays, Player, Request, Result, Route,
    source_audio_config,
};
use crate::dvd_play::AUDIO_CAPACITY;
use dvd_p4_host::audio::CpalAudioSink;
use dvd_p4_playback::overlay::{
    BUTTON_ACTION_DELAY_MS, MenuDirection, MenuInput, MenuInputContext,
};
use std::sync::atomic::Ordering;

pub(super) fn captions_differ(
    a: Option<&dvd_p4_cea608::Screen>,
    b: Option<&dvd_p4_cea608::Screen>,
) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a
            .iter()
            .zip(b)
            .any(|(a, b)| a != b && (a.glyph != '\0' || b.glyph != '\0')),
        (Some(s), None) | (None, Some(s)) => s.iter().any(|c| c.glyph != '\0'),
        (None, None) => false,
    }
}

// A still DVD menu can keep playing audio after its only picture. Defer an
// overlay swap only if the scheduler will submit a picture or field soon.
fn video_swap_due(
    pts: u64,
    refresh: Duration,
    field_lead: u32,
    picture: Option<u64>,
    field: Option<u64>,
) -> bool {
    let ticks =
        u64::try_from((refresh.as_nanos() * 90_000).div_ceil(1_000_000_000)).unwrap_or(u64::MAX);
    let deadline = pts
        .saturating_add(ticks)
        .saturating_add(u64::from(field_lead));
    [picture, field]
        .into_iter()
        .flatten()
        .any(|next| next <= deadline)
}

impl Player {
    pub(super) fn title_caption_index(&self, channel: usize) -> Option<usize> {
        channel.checked_sub(1).filter(|_| {
            self.route.as_ref().is_some_and(|r| {
                matches!(r.position.domain, crate::dvd_navigation::Domain::Title(_))
            })
        })
    }

    fn navigation_step(
        &mut self,
        step: impl FnOnce(&mut super::Navigator) -> Result<Option<Route>>,
    ) -> Result<Option<Route>> {
        let result = step(self.navigation.as_mut().ok_or("navigator absent")?);
        match result {
            Err(error) if error.is::<dvd_p4_playback::navigation::UnsupportedNavigation>() => {
                super::local_log(self.started, format_args!("{error}; keep current route"));
                self.notice_until = Some(Instant::now() + Duration::from_secs(3));
                if let Some(renderer) = &mut self.renderer {
                    renderer.set_overlay("Unsupported DVD action")?;
                }
                Ok(None)
            }
            result => result,
        }
    }

    pub(super) fn transition(&mut self, mut route: Route) -> Result<()> {
        route = self
            .navigation
            .as_ref()
            .ok_or("navigator absent")?
            .continuous_title_route(route)?;
        if let Some((title, end)) = self.chapter_limit {
            if !matches!(
                route.position.domain,
                crate::dvd_navigation::Domain::Title(_)
            ) || route.position.title != title
                || route.position.chapter > end
            {
                self.finished = true;
                return Ok(());
            }
            route = self
                .navigation
                .as_ref()
                .ok_or("navigator absent")?
                .through_chapter(route, end)?;
        }
        let epoch = self.buffers.epoch.checked_add(1).ok_or("epoch overflow")?;
        let resume_tick = self.navigation.as_mut().and_then(|n| n.resume_tick.take());
        let chapters = if matches!(
            route.position.domain,
            crate::dvd_navigation::Domain::Title(_)
        ) {
            self.navigation
                .as_ref()
                .ok_or("navigator absent")?
                .chapter_count()?
        } else {
            0
        };
        let route = Arc::new(route);
        let desired = source_audio_config(epoch, route.audio);
        if self.audio.config(epoch).sample_rate != desired.sample_rate
            || self.audio.config(epoch).format != desired.format
        {
            self.audio =
                CpalAudioSink::open_local_config(desired, AUDIO_CAPACITY, self.output_preference)?;
        } else {
            self.audio.start_epoch(self.audio.config(epoch))?;
        }
        self.audio.hold_start(true)?;
        self.video_prepared = false;
        self.background_deadline = None;
        self.worker_channels
            .store(self.audio.channels(), Ordering::Release);
        self.control.seek(Request {
            epoch,
            route: Some(Arc::clone(&route)),
            chapter: route.position.chapter,
            audio: 1,
            resume_tick,
        });
        self.buffers.reset(epoch);
        if let Some(renderer) = &mut self.renderer {
            renderer.hold_picture()?;
            renderer.flush_cadence();
        }
        self.audio.set_paused(self.paused_at.is_some())?;
        self.timeline = AudioTimeline::new(self.audio.config(epoch));
        self.title = route.position.title;
        self.chapter = route.position.chapter;
        self.chapters = chapters;
        self.route = Some(route);
        self.overlays = Overlays::default();
        self.subtitle_raster.reset_pipeline();
        self.clock_segments.clear();
        *self.cc_screens = [[dvd_p4_cea608::Cell::EMPTY; 480]; 4];
        self.menu_timing.reset_route();
        self.menu_number.clear();
        self.position_tick = resume_tick;
        self.anchored = false;
        self.handoff = dvd_p4_player_core::video_clock::Handoff::default();
        self.last_end_pts = 0;
        self.finished = false;
        self.has_picture = false;
        self.last_motion = Instant::now();
        self.last_rendered = 0;
        self.presented = 0;
        self.dropped = 0;
        Ok(())
    }
    fn skip_chapter(&mut self, next: bool) -> Result<()> {
        let Some(route) = &self.route else {
            return Ok(());
        };
        if !matches!(
            route.position.domain,
            crate::dvd_navigation::Domain::Title(_)
        ) {
            return Ok(());
        }
        let chapter = if next {
            self.chapter.saturating_add(1)
        } else {
            self.chapter.saturating_sub(1)
        };
        if chapter == 0 || chapter > self.chapters {
            return Ok(());
        }
        let title = u8::try_from(route.position.title)?;
        let nav = self.navigation.as_mut().ok_or("navigator absent")?;
        nav.title(false, title, chapter)?;
        let route = nav.route()?;
        self.transition(route)
    }
    pub(super) fn native_navigation_tick(&mut self, tick: u64) -> Result<u64> {
        let segment = self
            .clock_segments
            .iter()
            .rev()
            .find(|s| tick / 8 >= s.output_start)
            .copied();
        let sector = segment
            .map(|s| s.sector)
            .or_else(|| self.route.as_ref()?.cells.first().map(|c| c.first_sector.0));
        if let (Some(nav), Some(sector)) = (&mut self.navigation, sector)
            && self.route.as_ref().is_some_and(|r| {
                matches!(r.position.domain, crate::dvd_navigation::Domain::Title(_))
            })
        {
            nav.position_at_sector(sector)?;
        }
        Ok(segment.map_or(tick, |s| s.native_tick(tick)))
    }

    fn menu_pts(&self) -> u64 {
        let pts = self.position_tick.unwrap_or(0) / 8;
        if self.finished {
            pts.min(self.last_end_pts)
        } else {
            pts
        }
    }
    pub(super) fn update_menu_texture(&mut self) -> Result<bool> {
        let Some(route) = &self.route else {
            return Ok(false);
        };
        let Some(config) = self.config else {
            return Ok(false);
        };
        let pts = self.menu_pts();
        let phase = (pts / 45_000).is_multiple_of(2);
        let cc = self.title_caption_index(self.cc_channel);
        if let Some(index) = cc
            && self.cc_phase != phase
            && self.cc_screens[index]
                .iter()
                .any(|c| c.flash && c.glyph != '\0')
        {
            self.overlays.invalidate();
        }
        self.cc_phase = phase;
        if self.subtitle_raster.render(
            &mut self.overlays,
            pts,
            (config.width, config.height),
            &route.palette,
            self.menu_timing.action_pending(),
            route.subtitles_enabled,
        )? && let Some(renderer) = &mut self.renderer
        {
            if let Some(index) = cc {
                self.caption_painter.paint(
                    self.subtitle_raster.pixels_mut(),
                    (config.width, config.height),
                    &self.cc_screens[index],
                    phase,
                )?;
                self.subtitle_raster
                    .include_captions(self.caption_painter.painted_bounds());
            }
            let (pixels, damage) = self.subtitle_raster.update();
            let bytes = renderer.update_dvd_overlay_region(pixels, damage)?;
            if bytes == 0 {
                return Ok(false);
            }
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn redraw_menu(&mut self) -> Result<()> {
        if self.update_menu_texture()? {
            self.redraw_overlay_if_idle()?;
        }
        Ok(())
    }

    pub(super) fn redraw_overlay_if_idle(&self) -> Result<()> {
        let Some(renderer) = &self.renderer else {
            return Ok(());
        };
        if !self.has_picture {
            return Ok(());
        }
        let picture = self.buffers.video.front().map(|p| p.frame.pts_90khz);
        if self.paused_at.is_some()
            || self.finished
            || !video_swap_due(
                self.position_tick.unwrap_or(0) / 8,
                self.refresh_period(),
                renderer.field_lead_90khz(),
                picture,
                renderer.next_unit_pts(),
            )
        {
            renderer.redraw()?;
        }
        Ok(())
    }
    pub(super) fn menu_tick(&mut self, pts: u64) -> Result<()> {
        self.update_menu_overlays(pts);
        self.redraw_menu()?;
        self.finish_menu_tick()
    }

    pub(super) fn update_menu_overlays(&mut self, pts: u64) {
        if self.navigation.is_none() {
            return;
        }
        self.position_tick = Some(pts.saturating_mul(8));
        let time = self.menu_pts();
        let preferred = self
            .navigation
            .as_ref()
            .map_or(1, |n| (n.machine.system[8] >> 10) as u8);
        if let Some(command) = self.overlays.update(time, preferred) {
            self.menu_timing
                .queue_action(self.menu_time_origin.elapsed(), Duration::ZERO, command);
        }
        if let Some(nav) = &mut self.navigation {
            nav.machine.system[8] = u16::from(self.overlays.selected) << 10;
        }
    }

    pub(super) fn finish_menu_tick(&mut self) -> Result<()> {
        if self.navigation.is_none() {
            return Ok(());
        }
        if let Some(command) = self
            .menu_timing
            .take_action(self.menu_time_origin.elapsed())
        {
            let route = self.navigation_step(|nav| nav.activate(command))?;
            if let Some(route) = route {
                self.transition(route)?;
            } else if let Some(n) = &self.navigation {
                self.overlays.selected = (n.machine.system[8] >> 10) as u8;
            }
            return Ok(());
        }
        if self.finished && !self.menu_timing.completion_started() {
            let route = self.route.as_ref().ok_or("route absent")?;
            let still = self
                .navigation
                .as_ref()
                .ok_or("navigator absent")?
                .still(route)?;
            self.menu_timing
                .finish_route(self.menu_time_origin.elapsed(), still);
        }
        if self
            .menu_timing
            .take_route_end(self.menu_time_origin.elapsed())
        {
            let current = Arc::clone(self.route.as_ref().ok_or("route absent")?);
            let route = self.navigation_step(|nav| nav.end(&current))?;
            if let Some(route) = route {
                self.transition(route)?;
            }
        }
        Ok(())
    }
    fn select_button(&mut self, input: MenuInput) -> Result<()> {
        let context = MenuInputContext {
            pts_90khz: self.menu_pts(),
            pgc_prohibited: self.route.as_ref().map_or(0, |route| route.prohibited),
            paused: self.paused_at.is_some(),
            action_pending: self.menu_timing.action_pending(),
        };
        let Some(selection) = self.overlays.input(context, input) else {
            return Ok(());
        };
        if let Some(nav) = &mut self.navigation {
            nav.machine.system[8] = u16::from(selection.button) << 10;
        }
        if let Some(command) = selection.action {
            self.menu_timing.queue_action(
                self.menu_time_origin.elapsed(),
                Duration::from_millis(BUTTON_ACTION_DELAY_MS),
                command,
            );
        }
        self.redraw_menu()
    }
    fn menu_numeric_key(&mut self, key: &Key) -> Result<bool> {
        if self.overlays.active(self.menu_pts()).is_some() {
            use dvd_p4_host::video::MenuNumberInput;
            match self.menu_number.input(key) {
                MenuNumberInput::Pending => return Ok(true),
                MenuNumberInput::Submit(number) => {
                    self.select_button(MenuInput::Numeric {
                        number,
                        activate: true,
                    })?;
                    return Ok(true);
                }
                MenuNumberInput::Other => {}
            }
        } else {
            self.menu_number.clear();
        }
        Ok(false)
    }
    pub(super) fn menu_key(&mut self, key: &Key) -> Result<()> {
        if self.overlays.active(self.menu_pts()).is_none()
            && self.route.as_ref().is_some_and(|r| {
                matches!(r.position.domain, crate::dvd_navigation::Domain::Title(_))
            })
        {
            match key {
                Key::Named(NamedKey::ArrowRight) => return self.skip_chapter(true),
                Key::Named(NamedKey::ArrowLeft) => return self.skip_chapter(false),
                _ => {}
            }
        }
        if self.paused_at.is_some()
            && !matches!(key, Key::Character(t) if t.eq_ignore_ascii_case("c") || t.eq_ignore_ascii_case("s") || t.eq_ignore_ascii_case("t"))
        {
            return Ok(());
        }
        if let Key::Character(text) = key
            && text.eq_ignore_ascii_case("c")
        {
            let previous = self.title_caption_index(self.cc_channel);
            self.cc_channel = (self.cc_channel + 1) % 5;
            let next = self.title_caption_index(self.cc_channel);
            if captions_differ(
                previous.map(|i| &self.cc_screens[i]),
                next.map(|i| &self.cc_screens[i]),
            ) {
                self.overlays.invalidate();
            }
            return self.redraw_menu();
        }
        if self.menu_timing.action_pending() {
            return Ok(());
        }
        if self.menu_numeric_key(key)? {
            return Ok(());
        }
        if let Key::Character(text) = key
            && (text.eq_ignore_ascii_case("s") || text.eq_ignore_ascii_case("t"))
        {
            let prohibited = self.route.as_ref().map_or(0, |r| r.prohibited)
                | self
                    .overlays
                    .highlights
                    .as_ref()
                    .map_or(0, |h| h.prohibited);
            if prohibited & (1 << 21) == 0 {
                let tick = self.native_navigation_tick(self.menu_pts().saturating_mul(8))?;
                if let Some(nav) = &mut self.navigation
                    && let Some(route) = nav.subtitles(text.eq_ignore_ascii_case("t"), tick)?
                {
                    self.transition(route)?;
                }
            }
            return Ok(());
        }
        if let Key::Character(text) = key
            && text.eq_ignore_ascii_case("m")
        {
            let prohibited = self.route.as_ref().map_or(0, |r| r.prohibited)
                | self
                    .overlays
                    .highlights
                    .as_ref()
                    .map_or(0, |h| h.prohibited);
            let bit = if self
                .route
                .as_ref()
                .is_some_and(|r| r.position.domain == crate::dvd_navigation::Domain::Manager)
            {
                10
            } else {
                11
            };
            if prohibited & (1 << bit) != 0 {
                return Ok(());
            }
            let pts = self.menu_pts();
            let tick = self.native_navigation_tick(pts.saturating_mul(8))?;
            if let Some(route) = self.navigation_step(|nav| nav.menu(tick))? {
                self.transition(route)?;
            }
            return Ok(());
        }
        let direction = match key {
            Key::Named(NamedKey::ArrowUp) => Some(MenuDirection::Up),
            Key::Named(NamedKey::ArrowDown) => Some(MenuDirection::Down),
            Key::Named(NamedKey::ArrowLeft) => Some(MenuDirection::Left),
            Key::Named(NamedKey::ArrowRight) => Some(MenuDirection::Right),
            _ => None,
        };
        if let Some(direction) = direction {
            self.select_button(MenuInput::Move(direction))?;
        } else if *key == Key::Named(NamedKey::Enter) {
            self.select_button(MenuInput::Activate)?;
        }
        Ok(())
    }
    pub(super) fn menu_mouse(&mut self, activate: bool) -> Result<()> {
        self.menu_number.clear();
        if self.paused_at.is_some() {
            return Ok(());
        }
        if self.navigation.is_none() || self.menu_timing.action_pending() {
            return Ok(());
        }
        let Some((x, y)) = self
            .renderer
            .as_ref()
            .and_then(|renderer| renderer.source_point(self.cursor))
        else {
            return Ok(());
        };
        self.select_button(MenuInput::Point { x, y, activate })?;
        Ok(())
    }
}

#[cfg(test)]
mod overlay_tests {
    use super::captions_differ;
    use dvd_p4_cea608::Cell;

    #[test]
    fn caption_selection_compares_visible_cells_and_clears_old_text() {
        let mut screen = [Cell::EMPTY; 480];
        screen[4].flash = true;
        assert!(!captions_differ(None, Some(&screen)));
        assert!(!captions_differ(Some(&[Cell::EMPTY; 480]), Some(&screen)));
        screen[4].glyph = 'A';
        assert!(captions_differ(None, Some(&screen)));
        assert!(captions_differ(Some(&screen), None));
        assert!(!captions_differ(Some(&screen), Some(&screen)));
    }
}

#[cfg(test)]
mod redraw_tests {
    use super::{Duration, video_swap_due};

    #[test]
    fn still_menu_redraws_unless_a_picture_or_field_will_carry_the_highlight() {
        let due = |picture, field, lead| {
            video_swap_due(90_000, Duration::from_millis(20), lead, picture, field)
        };
        assert!(!due(None, None, 0)); // Single picture with continuing audio.
        assert!(!due(Some(180_000), None, 0)); // One second until the next picture.
        assert!(due(Some(91_800), None, 0));
        assert!(due(Some(180_000), Some(93_300), 1_500));
        assert!(!due(None, Some(93_301), 1_500));
    }
}
