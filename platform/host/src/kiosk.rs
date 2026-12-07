//! Persistent native shell around an isolated local playback session.
mod drive;
use drive::Status;
use dvd_p4_host::kiosk_ui::{KioskUi, Screen};
use glium::{
    Surface,
    winit::{
        event::{ElementState, Event, WindowEvent},
        event_loop::{ControlFlow, EventLoop},
        keyboard::{Key, NamedKey},
        window::Fullscreen,
    },
};
use std::{
    error::Error,
    ffi::OsString,
    io::{BufRead, Write},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
type Result<T> = std::result::Result<T, Box<dyn Error>>;

// Playback workers pass nested I/O errors back as text. Carry the final
// failure to the shell in the exit status so it arrives with child reaping.
const CSS_KEY_EXIT: i32 = 2;

pub(super) fn playback_exit_code(error: &str) -> i32 {
    if error.contains(crate::dvd_source::CSS_DISC_KEY_ERROR) {
        CSS_KEY_EXIT
    } else {
        1
    }
}

#[derive(Debug)]
enum Message {
    Drive(std::result::Result<Status, String>),
    Tray(std::result::Result<(), String>),
    Child(u64, String),
    Input(String),
}
struct Session {
    process: Child,
    input: ChildStdin,
    id: u64,
}
impl Session {
    fn send(&mut self, text: &str) -> std::io::Result<()> {
        writeln!(self.input, "{text}")
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}
struct Shell {
    screen: Screen,
    session: Option<Session>,
    generation: u64,
    drive_status: Status,
    inhibited: bool,
    selected: usize,
    last_input: Instant,
    exit_deadline: Option<Instant>,
    pending: Option<&'static str>,
    source: PathBuf,
    events: mpsc::Sender<Message>,
    tray: mpsc::Sender<bool>,
    dirty: bool,
}
impl Shell {
    fn show(&mut self, screen: Screen) {
        self.screen = screen;
        self.dirty = true;
        self.last_input = Instant::now();
    }
    fn start(&mut self) -> Result<()> {
        if self.session.is_some() {
            return Ok(());
        }
        self.inhibited = true;
        self.generation += 1;
        self.show(Screen::Reading);
        let mut process = Command::new(std::env::current_exe()?)
            .arg("play")
            .arg(&self.source)
            .arg("--first-play")
            .env("DVDP4_KIOSK_CHILD", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let input = process.stdin.take().ok_or("child stdin unavailable")?;
        let output = process.stdout.take().ok_or("child stdout unavailable")?;
        let events = self.events.clone();
        let id = self.generation;
        thread::spawn(move || {
            for line in std::io::BufReader::new(output)
                .lines()
                .map_while(std::result::Result::ok)
            {
                if events.send(Message::Child(id, line)).is_err() {
                    break;
                }
            }
        });
        self.session = Some(Session { process, input, id });
        Ok(())
    }
    fn finish_then(&mut self, action: &'static str) {
        self.pending = Some(action);
        if let Some(session) = &mut self.session {
            let _ = session.send("exit");
            self.exit_deadline = Some(Instant::now() + Duration::from_secs(2));
        }
        self.show(if action == "eject" {
            Screen::Ejecting
        } else {
            Screen::Reading
        });
    }
    fn action(&mut self, action: &str) -> Result<()> {
        self.last_input = Instant::now();
        if self.screen == Screen::Saver {
            self.show(
                if self.session.is_some() || self.drive_status == Status::Ready {
                    Screen::Stopped
                } else if self.drive_status == Status::Open {
                    Screen::Open
                } else {
                    Screen::Empty
                },
            );
            return Ok(());
        }
        match action {
            "eject" if self.pending.is_none() => {
                if self.drive_status == Status::Open && self.session.is_none() {
                    self.show(Screen::Reading);
                    self.tray.send(true)?;
                    self.pending = Some("tray");
                } else {
                    self.finish_then("eject");
                }
            }
            "restart" if self.drive_status == Status::Ready && self.pending.is_none() => {
                self.finish_then("restart");
            }
            "play" | "menu" if self.pending.is_none() => {
                if let Some(session) = &mut self.session {
                    session.send(if action == "menu" { "menu" } else { "resume" })?;
                    self.show(Screen::Playback);
                } else if self.drive_status == Status::Ready {
                    self.start()?;
                } else if self.drive_status == Status::Open {
                    self.show(Screen::Reading);
                    self.tray.send(true)?;
                    self.pending = Some("tray");
                } else {
                    self.inhibited = false;
                    self.show(Screen::Reading);
                }
            }
            "left" | "right" if self.screen == Screen::Stopped => {
                self.selected = (self.selected + if action == "left" { 3 } else { 1 }) % 4;
                self.dirty = true;
            }
            _ => (),
        }
        Ok(())
    }
    fn message(&mut self, message: Message) -> Result<()> {
        match message {
            Message::Drive(Ok(status)) => {
                self.drive_status = status;
                if matches!(status, Status::Empty | Status::Open) {
                    self.inhibited = false;
                    if self.pending.is_none() {
                        if self.session.is_some() {
                            self.finish_then("removed");
                        } else if self.screen != Screen::Saver {
                            let next = if self.drive_status == Status::Open {
                                Screen::Open
                            } else {
                                Screen::Empty
                            };
                            if self.screen != next {
                                self.show(next);
                            }
                        }
                    }
                } else if self.drive_status == Status::Ready
                    && !self.inhibited
                    && self.session.is_none()
                    && self.pending.is_none()
                {
                    self.start()?;
                }
            }
            Message::Drive(Err(error)) => {
                if self.screen != Screen::Error && self.pending.is_none() {
                    eprintln!("kiosk drive: {error}");
                    self.inhibited = true;
                    if self.session.is_some() {
                        self.finish_then("removed");
                    } else {
                        self.show(Screen::Error);
                    }
                }
            }
            Message::Tray(result) => {
                self.pending = None;
                match result {
                    Ok(()) => {
                        self.inhibited = false;
                        self.show(Screen::Reading);
                    }
                    Err(error) => {
                        eprintln!("kiosk tray: {error}");
                        self.inhibited = true;
                        self.show(if self.drive_status == Status::Open {
                            Screen::Open
                        } else {
                            Screen::Error
                        });
                    }
                }
            }
            Message::Child(id, line) if self.session.as_ref().is_some_and(|s| s.id == id) => {
                match line.as_str() {
                    "kiosk:ready" if self.pending.is_none() => self.show(Screen::Playback),
                    "kiosk:stopped" if self.pending.is_none() => {
                        self.selected = 0;
                        self.show(Screen::Stopped);
                    }
                    "kiosk:eject" => self.finish_then("eject"),
                    "kiosk:quit" => self.finish_then("quit"),
                    _ => (),
                }
            }
            Message::Input(input) => {
                if input == "quit" {
                    self.finish_then("quit");
                } else if self.screen == Screen::Playback {
                    if let Some(session) = &mut self.session {
                        session.send(&input)?;
                    }
                } else {
                    self.action(&input)?;
                }
            }
            Message::Child(_, _) => (),
        }
        Ok(())
    }
    fn tick(&mut self) -> Result<bool> {
        let status = self
            .session
            .as_mut()
            .map(|s| s.process.try_wait())
            .transpose()?
            .flatten();
        if status.is_some() || self.exit_deadline.is_some_and(|d| Instant::now() >= d) {
            self.session = None;
            self.exit_deadline = None;
            if self.pending.is_none() {
                self.show(match status.and_then(|s| s.code()) {
                    Some(0) => Screen::Stopped,
                    Some(CSS_KEY_EXIT) => Screen::CssKeyRequired,
                    _ => Screen::Error,
                });
            }
        }
        if self.session.is_none() && self.exit_deadline.is_none() {
            match self.pending.take() {
                Some("eject") => {
                    self.tray.send(false)?;
                    self.pending = Some("tray");
                }
                Some("restart") => self.start()?,
                Some("removed") => self.show(if self.drive_status == Status::Open {
                    Screen::Open
                } else {
                    Screen::Empty
                }),
                Some("quit") => return Ok(true),
                Some("tray") => self.pending = Some("tray"),
                _ => (),
            }
        }
        if matches!(self.screen, Screen::Empty | Screen::Open | Screen::Stopped)
            && self.last_input.elapsed() >= Duration::from_secs(60)
        {
            self.screen = Screen::Saver;
            self.dirty = true;
        }
        Ok(false)
    }
}

#[allow(deprecated, clippy::too_many_lines)]
pub(crate) fn run(args: &mut impl Iterator<Item = OsString>) -> Result<()> {
    let source = PathBuf::from(args.next().unwrap_or_else(|| "/dev/sr0".into()));
    if args.next().is_some() {
        return Err("kiosk accepts one Linux optical-drive path".into());
    }
    let event_loop = EventLoop::builder().build()?;
    let (window, display, pixel_aspect) =
        dvd_p4_host::video::create_window(&event_loop, "dvd-p4 · Kiosk", (720, 480))?;
    window.set_fullscreen(Some(Fullscreen::Borderless(window.current_monitor())));
    window.set_cursor_visible(false);
    let mut graphics = KioskUi::new(&display)?;
    let (events, receiver) = mpsc::channel();
    let (tray, commands) = mpsc::channel();
    let drive_source = source.clone();
    let drive_events = events.clone();
    thread::spawn(move || {
        loop {
            match commands.recv_timeout(Duration::from_millis(750)) {
                Ok(close) => {
                    if drive_events
                        .send(Message::Tray(
                            drive::tray(&drive_source, close).map_err(|e| e.to_string()),
                        ))
                        .is_err()
                    {
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => (),
            }
            if drive_events
                .send(Message::Drive(
                    drive::status(&drive_source).map_err(|e| e.to_string()),
                ))
                .is_err()
            {
                break;
            }
        }
    });
    let input_events = events.clone();
    thread::spawn(move || {
        for line in std::io::stdin()
            .lock()
            .lines()
            .map_while(std::result::Result::ok)
        {
            if input_events.send(Message::Input(line)).is_err() {
                break;
            }
        }
    });
    let mut shell = Shell {
        screen: Screen::Reading,
        session: None,
        generation: 0,
        drive_status: Status::NotReady,
        inhibited: false,
        selected: 0,
        last_input: Instant::now(),
        exit_deadline: None,
        pending: None,
        source,
        events,
        tray,
        dirty: true,
    };
    let started = Instant::now();
    let mut next_frame = Instant::now();
    let mut visible_screen = Screen::Reading;
    let failure = std::rc::Rc::new(std::cell::RefCell::new(None));
    let loop_failure = failure.clone();
    event_loop.run(move |event, target| {
        target.set_control_flow(ControlFlow::WaitUntil(next_frame));
        let result: Result<()> = (|| {
            match event {
                Event::WindowEvent {
                    event: WindowEvent::CloseRequested,
                    ..
                } => shell.finish_then("quit"),
                Event::WindowEvent {
                    event: WindowEvent::Resized(size),
                    ..
                } if size.width > 0 && size.height > 0 => {
                    display.resize((size.width, size.height));
                    shell.dirty = true;
                }
                Event::WindowEvent {
                    event: WindowEvent::KeyboardInput { event, .. },
                    ..
                } if event.state == ElementState::Pressed && !event.repeat => {
                    let action = match event.logical_key {
                        Key::Named(NamedKey::ArrowLeft) => "left",
                        Key::Named(NamedKey::ArrowRight) => "right",
                        Key::Named(NamedKey::Enter) => {
                            if shell.screen == Screen::Stopped {
                                ["play", "restart", "menu", "eject"][shell.selected]
                            } else {
                                "play"
                            }
                        }
                        Key::Named(NamedKey::Space) => "play",
                        Key::Character(ref s) if s.eq_ignore_ascii_case("e") => "eject",
                        Key::Character(ref s) if s.eq_ignore_ascii_case("r") => "restart",
                        Key::Character(ref s) if s.eq_ignore_ascii_case("m") => "menu",
                        Key::Character(ref s) if s.eq_ignore_ascii_case("q") => "quit",
                        _ => "wake",
                    };
                    if action == "quit" {
                        shell.finish_then("quit");
                    } else {
                        shell.action(action)?;
                    }
                }
                Event::WindowEvent {
                    event: WindowEvent::RedrawRequested,
                    ..
                } => shell.dirty = true,
                Event::AboutToWait => {
                    for message in receiver.try_iter().take(64) {
                        shell.message(message)?;
                    }
                    if shell.tick()? {
                        target.exit();
                        return Ok(());
                    }
                    if shell.screen != visible_screen {
                        eprintln!("kiosk screen={:?}", shell.screen);
                        window.set_title(&format!("dvd-p4 · Kiosk · {:?}", shell.screen));
                        if visible_screen == Screen::Playback {
                            window.focus_window();
                        }
                        visible_screen = shell.screen;
                    }
                    let animated = matches!(
                        shell.screen,
                        Screen::Reading | Screen::Saver | Screen::Ejecting
                    );
                    if shell.screen != Screen::Playback
                        && (shell.dirty || animated)
                        && Instant::now() >= next_frame
                    {
                        if shell.dirty {
                            let detail = match shell.screen {
                                Screen::Empty => "E  OPEN TRAY",
                                Screen::Open => "INSERT A DISC AND CLOSE THE TRAY",
                                Screen::Reading => "STARTS AUTOMATICALLY  ·  E  EJECT",
                                Screen::Error => "ENTER  RETRY  ·  E  EJECT",
                                Screen::CssKeyRequired => {
                                    "SET A VALID CSS KEY AND RESTART THE KIOSK"
                                }
                                Screen::Ejecting => "PLEASE WAIT",
                                _ => "",
                            };
                            graphics.update(&display, shell.screen, detail, shell.selected)?;
                            shell.dirty = false;
                        }
                        let mut frame = display.draw();
                        frame.clear_color(0., 0., 0., 1.);
                        graphics.draw(&mut frame, started.elapsed().as_secs_f32(), pixel_aspect)?;
                        frame.finish()?;
                    }
                    if Instant::now() >= next_frame {
                        next_frame = Instant::now()
                            + Duration::from_millis(if shell.screen == Screen::Saver {
                                33
                            } else {
                                66
                            });
                    }
                    target.set_control_flow(ControlFlow::WaitUntil(next_frame));
                }
                _ => (),
            }
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!("kiosk: {error}");
            shell.session = None;
            shell.pending = None;
            shell.exit_deadline = None;
            shell.inhibited = true;
            let already_failed = shell.screen == Screen::Error;
            shell.show(Screen::Error);
            if already_failed {
                *loop_failure.borrow_mut() = Some(error.to_string());
                target.exit();
            }
        }
    })?;
    if let Some(error) = failure.borrow_mut().take() {
        return Err(error.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn shell(screen: Screen) -> (Shell, mpsc::Receiver<bool>) {
        let (events, _) = mpsc::channel();
        let (tray, commands) = mpsc::channel();
        (
            Shell {
                screen,
                session: None,
                generation: 0,
                drive_status: Status::Ready,
                inhibited: true,
                selected: 0,
                last_input: Instant::now(),
                exit_deadline: None,
                pending: None,
                source: "/unused-test-drive".into(),
                events,
                tray,
                dirty: false,
            },
            commands,
        )
    }
    #[test]
    fn stopped_or_failed_disc_waits_for_input_instead_of_restarting() {
        for state in [Screen::Stopped, Screen::Error, Screen::CssKeyRequired] {
            let (mut shell, _) = shell(state);
            for _ in 0..4 {
                shell.message(Message::Drive(Ok(Status::Ready))).unwrap();
                shell.tick().unwrap();
            }
            assert_eq!(shell.screen, state);
            assert!(shell.session.is_none());
            shell.message(Message::Drive(Ok(Status::Open))).unwrap();
            assert!(!shell.inhibited);
            assert_eq!(shell.screen, Screen::Open);
        }
    }
    #[test]
    fn reaped_child_reports_a_css_key_failure_separately_from_other_errors() {
        for (error, expected) in [
            (
                r#"Device(Custom { kind: Other, error: "drive read: CssDiscKey. This DVD requires a valid CSS key." })"#,
                Screen::CssKeyRequired,
            ),
            ("drive read: CssAuthentication", Screen::Error),
        ] {
            let (mut shell, _) = shell(Screen::Playback);
            let mut process = Command::new("sh")
                .args([
                    "-c",
                    r#"exit "$1""#,
                    "sh",
                    &playback_exit_code(error).to_string(),
                ])
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            let input = process.stdin.take().unwrap();
            process.wait().unwrap();
            shell.session = Some(Session {
                process,
                input,
                id: 1,
            });
            shell.tick().unwrap();
            assert_eq!(shell.screen, expected);
        }
    }
    #[test]
    fn eject_waits_for_tray_result_and_does_not_restart_loaded_disc() {
        let (mut shell, tray) = shell(Screen::Stopped);
        shell.action("eject").unwrap();
        assert_eq!(shell.screen, Screen::Ejecting);
        shell.tick().unwrap();
        assert!(!tray.try_recv().unwrap());
        shell.message(Message::Drive(Ok(Status::Ready))).unwrap();
        shell.tick().unwrap();
        assert!(shell.session.is_none());
        assert_eq!(shell.pending, Some("tray"));
        shell.message(Message::Tray(Ok(()))).unwrap();
        shell.message(Message::Drive(Ok(Status::Open))).unwrap();
        assert_eq!(shell.screen, Screen::Open);
        assert!(!shell.inhibited);
        shell.action("play").unwrap();
        assert!(tray.try_recv().unwrap());
        assert_eq!(shell.pending, Some("tray"));
    }
    #[test]
    fn saver_wakes_without_activating_and_polling_does_not_reset_idle_time() {
        let (mut shell, _) = shell(Screen::Stopped);
        shell.last_input = Instant::now().checked_sub(Duration::from_secs(61)).unwrap();
        shell.message(Message::Drive(Ok(Status::Ready))).unwrap();
        shell.tick().unwrap();
        assert_eq!(shell.screen, Screen::Saver);
        shell.action("eject").unwrap();
        assert_eq!(shell.screen, Screen::Stopped);
        assert!(shell.pending.is_none());
        assert!(shell.session.is_none());
        shell.action("left").unwrap();
        assert_eq!(shell.selected, 3);
        shell.action("right").unwrap();
        assert_eq!(shell.selected, 0);
    }
    #[test]
    fn stale_child_messages_cannot_replace_error_or_start_playback() {
        let (mut shell, _) = shell(Screen::Error);
        shell
            .message(Message::Child(1, "kiosk:ready".into()))
            .unwrap();
        shell
            .message(Message::Child(1, "kiosk:eject".into()))
            .unwrap();
        assert_eq!(shell.screen, Screen::Error);
        assert!(shell.pending.is_none());
    }
}
