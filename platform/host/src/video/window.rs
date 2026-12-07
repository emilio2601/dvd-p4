//! Window context creation with a GLES 2.0 fallback.
#![allow(unsafe_code)]

use super::{VideoSinkError, WindowDisplay, backend};
use glium::{
    Display,
    glutin::{
        config::ConfigTemplateBuilder,
        context::{ContextApi, ContextAttributesBuilder, Version},
        display::GetGlDisplay,
        prelude::*,
        surface::{SurfaceAttributesBuilder, SwapInterval, WindowSurface},
    },
    winit::{
        dpi::PhysicalSize,
        event_loop::EventLoop,
        window::{Fullscreen, Window, WindowAttributes},
    },
};
use glutin_winit::{ApiPreference, DisplayBuilder};
use raw_window_handle::HasWindowHandle;
use std::num::NonZeroU32;

/// Creates a window with desktop OpenGL or GLES 2.0.
/// Linux uses EGL first. All video entry points use this context setup.
/// An active composite monitor uses borderless fullscreen and a 4:3 picture.
/// The last return value is the output pixel width/height ratio.
///
/// # Errors
/// Returns an error if the window, context, surface, or display fails.
///
/// # Panics
/// Panics if the driver reports no window framebuffer configuration.
pub fn create_window(
    event_loop: &EventLoop<()>,
    title: &str,
    size: (u32, u32),
) -> Result<(Window, WindowDisplay, (u32, u32)), VideoSinkError> {
    create_window_with_visibility(event_loop, title, size, true)
}

/// Creates a video window that can remain hidden until the first picture.
/// # Errors
/// Returns a window or graphics error.
/// # Panics
/// Panics if the driver reports no framebuffer configuration.
pub fn create_window_with_visibility(
    event_loop: &EventLoop<()>,
    title: &str,
    size: (u32, u32),
    visible: bool,
) -> Result<(Window, WindowDisplay, (u32, u32)), VideoSinkError> {
    let attributes = WindowAttributes::default()
        .with_visible(visible)
        .with_title(title)
        .with_inner_size(PhysicalSize::new(size.0, size.1));
    let preference = if cfg!(target_os = "linux") {
        ApiPreference::PreferEgl
    } else {
        ApiPreference::FallbackEgl
    };
    let (window, config) = DisplayBuilder::new()
        .with_preference(preference)
        .with_window_attributes(Some(attributes))
        .build(event_loop, ConfigTemplateBuilder::new(), |mut configs| {
            configs.next().expect("no window framebuffer configuration")
        })
        .map_err(backend)?;
    let window = window.ok_or_else(|| backend("no video window"))?;
    let mut output_pixel_aspect = (1, 1);
    if let Some((monitor, detection)) = super::output::composite_monitor(&window) {
        let size = monitor.size();
        output_pixel_aspect = composite_pixel_aspect((size.width, size.height))
            .ok_or(VideoSinkError::InvalidConfiguration)?;
        window.set_decorations(false);
        window.set_outer_position(monitor.position());
        let _ = window.request_inner_size(size);
        window.set_fullscreen(Some(Fullscreen::Borderless(Some(monitor.clone()))));
        crate::diagnostic_log!(
            "video output={:?} detection={} raster={}x{} fullscreen=true tv_aspect=4:3(default) pixel_aspect={}:{}",
            monitor.name(),
            detection,
            size.width,
            size.height,
            output_pixel_aspect.0,
            output_pixel_aspect.1,
        );
    }
    let handle = window.window_handle().map_err(backend)?.as_raw();
    let gl_display = config.display();
    let desktop = ContextAttributesBuilder::new().build(Some(handle));
    let gles = ContextAttributesBuilder::new()
        .with_context_api(ContextApi::Gles(Some(Version::new(2, 0))))
        .build(Some(handle));
    // SAFETY: The configuration and context use the same display. The window
    // owns the raw handle and remains alive during both creation attempts.
    let context = unsafe {
        gl_display
            .create_context(&config, &desktop)
            .or_else(|desktop_error| {
                gl_display
                    .create_context(&config, &gles)
                    .map_err(|gles_error| {
                        backend(format!(
                            "desktop OpenGL: {desktop_error}; GLES 2.0: {gles_error}"
                        ))
                    })
            })
    }?;
    let dimensions = window.inner_size();
    let surface_attributes = SurfaceAttributesBuilder::<WindowSurface>::new().build(
        handle,
        NonZeroU32::new(dimensions.width.max(1)).unwrap(),
        NonZeroU32::new(dimensions.height.max(1)).unwrap(),
    );
    // SAFETY: The surface uses the same display and configuration as the
    // context. The window owns its handle and is returned with the display.
    let surface = unsafe { gl_display.create_window_surface(&config, &surface_attributes) }
        .map_err(backend)?;
    let context = context.make_current(&surface).map_err(backend)?;
    surface
        .set_swap_interval(&context, SwapInterval::Wait(NonZeroU32::new(1).unwrap()))
        .map_err(backend)?;
    let display = Display::from_context_surface(context, surface).map_err(backend)?;
    crate::diagnostic_log!(
        "video renderer={:?} version={:?}",
        display.get_opengl_renderer_string(),
        display.get_opengl_version()
    );
    Ok((window, display, output_pixel_aspect))
}

// The full composite raster represents a 4:3 picture by default.
// Pixel width/height = picture aspect divided by raster aspect.
pub(super) fn composite_pixel_aspect(size: (u32, u32)) -> Option<(u32, u32)> {
    if size.0 == 0 || size.1 == 0 {
        return None;
    }
    let numerator = size.1.checked_mul(4)?;
    let denominator = size.0.checked_mul(3)?;
    let (mut a, mut b) = (numerator, denominator);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    Some((numerator / a, denominator / a))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composite_pixel_shape_depends_on_the_active_raster() {
        assert_eq!(composite_pixel_aspect((720, 480)), Some((8, 9)));
        assert_eq!(composite_pixel_aspect((720, 576)), Some((16, 15)));
        assert_eq!(composite_pixel_aspect((720, 240)), Some((4, 9)));
        assert_eq!(composite_pixel_aspect((0, 480)), None);
        assert_eq!(composite_pixel_aspect((720, 0)), None);
        assert_eq!(composite_pixel_aspect((u32::MAX, 480)), None);
    }
}
