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
impl Player {
    pub(super) fn transition(&mut self, route: Route) -> Result<()> {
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
        self.audio.set_paused(self.paused_at.is_some())?;
        self.timeline = AudioTimeline::new(self.audio.config(epoch));
        self.title = route.position.title;
        self.chapter = route.position.chapter;
        self.chapters = chapters;
        self.route = Some(route);
        self.overlays = Overlays::default();
        *self.cc_screens = [[dvd_p4_cea608::Cell::EMPTY; 480]; 4];
        self.silent_start = None;
        self.menu_timing.reset_route();
        self.position_tick = resume_tick;
        self.anchored = false;
        self.tail = None;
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
    fn menu_pts(&self) -> u64 {
        let pts = self.position_tick.unwrap_or(0) / 8;
        if self.finished {
            pts.min(self.last_end_pts)
        } else {
            pts
        }
    }
    pub(super) fn redraw_menu(&mut self) -> Result<()> {
        let Some(route) = &self.route else {
            return Ok(());
        };
        let Some(config) = self.config else {
            return Ok(());
        };
        let pts = self.menu_pts();
        let phase = (pts / 45_000).is_multiple_of(2);
        if self.cc_channel != 0 && self.cc_phase != phase {
            self.overlays.invalidate();
        }
        self.cc_phase = phase;
        if let Some(mut pixels) = self.overlays.render(
            pts,
            (config.width, config.height),
            &route.palette,
            self.menu_timing.action_pending(),
            route.subtitles_enabled,
        )? && let Some(renderer) = &mut self.renderer
        {
            if self.cc_channel != 0
                && matches!(
                    route.position.domain,
                    crate::dvd_navigation::Domain::Title(_)
                )
            {
                dvd_p4_host::video::paint_captions(
                    &mut pixels,
                    (config.width, config.height),
                    &self.cc_screens[self.cc_channel - 1],
                    phase,
                )?;
            }
            renderer.set_dvd_overlay(&pixels)?;
            if self.has_picture {
                renderer.redraw()?;
            }
        }
        Ok(())
    }
    pub(super) fn menu_tick(&mut self, pts: u64) -> Result<()> {
        if self.navigation.is_none() {
            return Ok(());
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
        self.redraw_menu()?;
        if let Some(command) = self
            .menu_timing
            .take_action(self.menu_time_origin.elapsed())
        {
            let route = self
                .navigation
                .as_mut()
                .ok_or("navigator absent")?
                .activate(command)?;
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
            let route = self
                .navigation
                .as_mut()
                .ok_or("navigator absent")?
                .end(self.route.as_ref().ok_or("route absent")?)?;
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
    pub(super) fn menu_key(&mut self, key: &Key) -> Result<()> {
        if self
            .route
            .as_ref()
            .is_some_and(|r| matches!(r.position.domain, crate::dvd_navigation::Domain::Title(_)))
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
            self.cc_channel = (self.cc_channel + 1) % 5;
            self.overlays.invalidate();
            return self.redraw_menu();
        }
        if self.menu_timing.action_pending() {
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
                let tick = self.menu_pts().saturating_mul(8);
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
            let tick = pts.saturating_mul(8);
            if let Some(n) = &mut self.navigation
                && let Some(route) = n.menu(tick)?
            {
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
        if self.paused_at.is_some() {
            return Ok(());
        }
        if self.navigation.is_none() || self.menu_timing.action_pending() {
            return Ok(());
        }
        let Some(config) = self.config else {
            return Ok(());
        };
        let Some(viewport) = dvd_p4_player_core::geometry::Viewport::fit(
            (config.width, config.height),
            (config.display_aspect_num, config.display_aspect_den),
            self.framebuffer,
        ) else {
            return Ok(());
        };
        let Some((x, y)) = viewport.source_point(self.cursor.0, self.cursor.1) else {
            return Ok(());
        };
        self.select_button(MenuInput::Point { x, y, activate })?;
        Ok(())
    }
}
