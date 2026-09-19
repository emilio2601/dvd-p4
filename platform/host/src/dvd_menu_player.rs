//! Menu event-loop behavior; decoding stays on the existing bounded worker.
use super::{
    Arc, AudioTimeline, Duration, Instant, Key, NamedKey, Overlays, Player, Request, Result, Route,
    audio_config,
};
impl Player {
    pub(super) fn transition(&mut self, route: Route) -> Result<()> {
        let epoch = self.buffers.epoch.checked_add(1).ok_or("epoch overflow")?;
        let resume_tick = self.navigation.as_mut().and_then(|n| n.resume_tick.take());
        let route = Arc::new(route);
        self.control.seek(Request {
            epoch,
            route: Some(Arc::clone(&route)),
            chapter: route.position.chapter,
            audio: 1,
            resume_tick,
        });
        self.buffers.reset(epoch);
        self.audio
            .start_epoch(audio_config(epoch, self.audio.channels()))?;
        self.audio.set_paused(self.paused_at.is_some())?;
        self.timeline = AudioTimeline::new(audio_config(epoch, self.audio.channels()));
        self.title = route.position.title;
        self.route = Some(route);
        self.overlays = Overlays::default();
        *self.cc_screens = [[dvd_p4_cea608::Cell::EMPTY; 480]; 4];
        self.silent_start = None;
        self.still_deadline = None;
        self.completion_handled = false;
        self.action_pending = None;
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
        if resume_tick.is_none()
            && let Some(renderer) = &self.renderer
        {
            renderer.clear()?;
        }
        Ok(())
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
            self.action_pending.is_some(),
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
            self.action_pending = Some((Instant::now(), command));
        }
        if let Some(nav) = &mut self.navigation {
            nav.machine.system[8] = u16::from(self.overlays.selected) << 10;
        }
        self.redraw_menu()?;
        if let Some((deadline, command)) = self.action_pending
            && Instant::now() >= deadline
        {
            self.action_pending = None;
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
        if self.finished && !self.completion_handled {
            self.completion_handled = true;
            let route = self.route.as_ref().ok_or("route absent")?;
            let still = self
                .navigation
                .as_ref()
                .ok_or("navigator absent")?
                .still(route)?;
            if still != 255 {
                self.still_deadline = Some(Instant::now() + Duration::from_secs(u64::from(still)));
            }
        }
        if self
            .still_deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.still_deadline = None;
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
    fn select_button(&mut self, button: u8, activate: bool) -> Result<()> {
        let pts = self.menu_pts();
        let Some(h) = self.overlays.active(pts) else {
            return Ok(());
        };
        // Button selection and activation share UOP bit 17.
        let prohibited = h.prohibited | self.route.as_ref().map_or(0, |r| r.prohibited);
        if prohibited & (1 << 17) != 0 {
            return Ok(());
        }
        let Some(b) = h.button(button) else {
            return Ok(());
        };
        let changed = self.overlays.selected != button;
        let command = b.command;
        let auto = b.auto_action;
        self.overlays.selected = button;
        if let Some(n) = &mut self.navigation {
            n.machine.system[8] = u16::from(button) << 10;
        }
        if activate || changed && auto {
            self.action_pending = Some((Instant::now() + Duration::from_millis(120), command));
        }
        self.redraw_menu()
    }
    pub(super) fn menu_key(&mut self, key: &Key) -> Result<()> {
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
        if self.action_pending.is_some() {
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
            Key::Named(NamedKey::ArrowUp) => Some(0),
            Key::Named(NamedKey::ArrowDown) => Some(1),
            Key::Named(NamedKey::ArrowLeft) => Some(2),
            Key::Named(NamedKey::ArrowRight) => Some(3),
            _ => None,
        };
        if let Some(direction) = direction {
            let button = self
                .overlays
                .active(self.menu_pts())
                .and_then(|h| h.button(self.overlays.selected))
                .map(|b| b.neighbours[direction]);
            if let Some(button) = button {
                self.select_button(button, false)?;
            }
        } else if *key == Key::Named(NamedKey::Enter) {
            self.select_button(self.overlays.selected, true)?;
        }
        Ok(())
    }
    pub(super) fn menu_mouse(&mut self, activate: bool) -> Result<()> {
        if self.paused_at.is_some() {
            return Ok(());
        }
        if self.navigation.is_none() || self.action_pending.is_some() {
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
        let button = self
            .overlays
            .active(self.menu_pts())
            .and_then(|h| h.hit(x, y));
        if let Some(button) = button {
            self.select_button(button, activate)?;
        }
        Ok(())
    }
}
