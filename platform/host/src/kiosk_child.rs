//! Private line protocol between the kiosk shell and its owned playback child.
use super::{Player, Result};
use glium::winit::{
    keyboard::{Key, NamedKey},
    window::Window,
};
use std::{
    io::BufRead,
    sync::mpsc,
    time::{Duration, Instant},
};

pub(super) struct Controls {
    input: mpsc::Receiver<String>,
    pub(super) stopped: bool,
    until: Instant,
    display: bool,
}
impl Controls {
    pub(super) fn new() -> Self {
        let (send, input) = mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::stdin()
                .lock()
                .lines()
                .map_while(std::result::Result::ok)
            {
                if send.send(line).is_err() {
                    return;
                }
            }
            let _ = send.send("exit".into());
        });
        Self {
            input,
            stopped: false,
            until: Instant::now(),
            display: false,
        }
    }
    pub(super) fn key(
        &mut self,
        key: &Key,
        player: &mut Player,
        window: &Window,
    ) -> Result<Option<bool>> {
        let command = match key {
            Key::Named(NamedKey::Escape | NamedKey::MediaStop) => "stop",
            Key::Named(NamedKey::Space | NamedKey::MediaPlayPause) => "pause",
            Key::Character(s) if s.eq_ignore_ascii_case("e") => "eject",
            Key::Character(s) if s.eq_ignore_ascii_case("q") => "quit",
            Key::Character(s) if s.eq_ignore_ascii_case("d") => "display",
            _ => return Ok(None),
        };
        self.command(command, player, window).map(Some)
    }
    fn command(&mut self, command: &str, player: &mut Player, window: &Window) -> Result<bool> {
        match command {
            "exit" => return Ok(true),
            "eject" | "quit" => {
                println!("kiosk:{command}");
                return Ok(false);
            }
            "stop" => {
                if player.paused_at.is_none() {
                    player.change_pause()?;
                }
                self.stopped = true;
                window.set_visible(false);
                println!("kiosk:stopped");
            }
            "resume" | "menu" => {
                if player.paused_at.is_some() {
                    player.toggle_pause()?;
                }
                if command == "menu" {
                    player.menu_key(&Key::Character("m".into()))?;
                }
                self.stopped = false;
                window.set_visible(true);
                window.focus_window();
                self.until = Instant::now() + Duration::from_secs(3);
            }
            "pause" => {
                player.toggle_pause()?;
                self.until = Instant::now() + Duration::from_secs(3);
            }
            "display" => {
                self.display = !self.display;
                self.until = Instant::now();
            }
            "up" | "down" | "left" | "right" | "enter" => {
                let key = match command {
                    "up" => NamedKey::ArrowUp,
                    "down" => NamedKey::ArrowDown,
                    "left" => NamedKey::ArrowLeft,
                    "right" => NamedKey::ArrowRight,
                    _ => NamedKey::Enter,
                };
                player.menu_key(&Key::Named(key))?;
            }
            _ => (),
        }
        Ok(false)
    }
    pub(super) fn tick(&mut self, player: &mut Player, window: &Window) -> Result<bool> {
        for _ in 0..32 {
            let Ok(command) = self.input.try_recv() else {
                break;
            };
            if self.command(&command, player, window)? {
                return Ok(true);
            }
        }
        if let Some(renderer) = &mut player.renderer {
            let show = !self.stopped && (self.display || Instant::now() < self.until);
            let seconds = player.position_tick.unwrap_or(0) / 720_000;
            let text = show.then(|| {
                let status = if player.paused_at.is_some() {
                    "Ⅱ PAUSE"
                } else {
                    "▶ PLAY"
                };
                let elapsed = format!(
                    "{:02}:{:02}:{:02}",
                    seconds / 3600,
                    seconds / 60 % 60,
                    seconds % 60
                );
                if self.display {
                    format!(
                        "{status}\nTITLE {:02}   CHAPTER {:02}\nELAPSED {elapsed}",
                        player.title, player.chapter
                    )
                } else {
                    format!("{status}\n{elapsed}")
                }
            });
            let changed = renderer.set_player_osd(text.as_deref())?;
            if changed && player.paused_at.is_some() && !self.stopped {
                renderer.redraw()?;
            }
        }
        Ok(false)
    }
}
