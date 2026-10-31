//! The local and P4 receiver windows share cursor inactivity behavior.
use std::time::{Duration, Instant};

use glium::winit::{
    event::{Event, WindowEvent},
    window::Window,
};

/// Shows the cursor on mouse activity and hides it after two idle seconds.
pub struct CursorVisibility {
    last_activity: Instant,
    visible: bool,
}

impl Default for CursorVisibility {
    fn default() -> Self {
        Self {
            last_activity: Instant::now(),
            visible: true,
        }
    }
}

impl CursorVisibility {
    /// Updates a window's cursor without changing mouse input or menu selection.
    pub fn handle_event<T>(&mut self, window: &Window, event: &Event<T>) {
        let visible = match event {
            Event::WindowEvent {
                event:
                    WindowEvent::CursorMoved { .. }
                    | WindowEvent::CursorEntered { .. }
                    | WindowEvent::CursorLeft { .. }
                    | WindowEvent::MouseInput { .. }
                    | WindowEvent::MouseWheel { .. },
                ..
            } => {
                self.last_activity = Instant::now();
                true
            }
            Event::AboutToWait if self.last_activity.elapsed() >= Duration::from_secs(2) => false,
            _ => return,
        };
        if visible != self.visible {
            window.set_cursor_visible(visible);
            self.visible = visible;
        }
    }
}
