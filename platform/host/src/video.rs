//! Cross-platform Wayland/EGL-first YUV420 video presentation.

mod cadence;
mod cursor;
mod dvd_overlay;
pub(crate) mod subtitle_raster;
pub use cursor::CursorVisibility;
pub use subtitle_raster::SubtitleRaster;
pub mod output;
mod preparation;
mod probe_fields;
mod render;
mod window;
pub use window::{create_window, create_window_with_visibility};

pub use crate::caption_text::{CaptionPainter, paint_captions};
use dvd_p4_companion_protocol::NavAction;
use dvd_p4_playback::captions::CaptionScreens;
use dvd_p4_player_core::output::{VideoGate, VideoPermit};
use dvd_p4_player_core::presentation::{CaptionChannel, PlayerCommand};

use crate::playback::ProxyControl;

use std::{
    borrow::Cow,
    cell::Cell,
    collections::VecDeque,
    error::Error,
    fmt,
    sync::{Arc, mpsc},
    time::Duration,
};

use dvd_p4_player_core::presentation::{
    ColourMatrix, PixelFormat, VideoConfig, VideoFrame, VideoRange,
};
use glium::{
    Display, DrawParameters, Frame, Program, Surface, VertexBuffer,
    backend::Facade,
    implement_vertex,
    index::{NoIndices, PrimitiveType},
    texture::{ClientFormat, MipmapsOption, RawImage2d, Texture2d, UncompressedFloatFormat},
    uniform,
    uniforms::{
        AsUniformValue, MagnifySamplerFilter, MinifySamplerFilter, SamplerBehavior,
        SamplerWrapFunction, UniformValue,
    },
};

use dvd_p4_player_core::output::VideoTiming;

/// Video backend or frame validation failure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VideoSinkError {
    /// The configuration is outside the canonical MVP profile.
    InvalidConfiguration,
    /// Frame metadata belongs to another discontinuity epoch.
    StaleEpoch { expected: u32, actual: u32 },
    /// Frame bytes do not match the configured visible YUV420 planes.
    InvalidFrameLength { expected: u32, actual: usize },
    /// EGL/OpenGL setup, upload, drawing, or presentation failed.
    Backend(String),
}

impl fmt::Display for VideoSinkError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl Error for VideoSinkError {}

pub use dvd_p4_player_core::output::VideoSink;

#[derive(Clone, Copy)]
struct Vertex {
    position: [f32; 2],
    tex_coord: [f32; 2],
}

implement_vertex!(Vertex, position, tex_coord);

type WindowDisplay = Display<glium::glutin::surface::WindowSurface>;

/// OpenGL/OpenGL ES YUV renderer used with Winit's Wayland-first window.
pub struct GliumVideoSink {
    display: WindowDisplay,
    framebuffer_dimensions: Cell<(u32, u32)>,
    config: VideoConfig,
    output_pixel_aspect: (u32, u32),
    vertices: VertexBuffer<Vertex>,
    indices: NoIndices,
    program: Program,
    blit_program: Program,
    raster: Option<Texture2d>,
    held_image: Option<Texture2d>,
    preroll_cadence: Option<cadence::CadenceState>,
    raster_dimensions: (u32, u32),
    probe_dimensions: Option<(u32, u32)>,
    output_info: output::OutputInfo,
    last_output_poll: std::time::Instant,
    cadence: Option<cadence::CadenceState>,
    sampler_objects: bool,
    y: PlaneTexture,
    cb: PlaneTexture,
    cr: PlaneTexture,
    prepared_planes: [Option<[PlaneTexture; 3]>; 2],
    preparation: preparation::Plan,
    upload_cost: [preparation::Estimate; 6],
    draw_cost: Cell<Duration>,
    dvd_overlay: dvd_overlay::OverlayTexture,
    overlay: Option<crate::overlay::Overlay>,
    player_osd: Option<crate::kiosk_ui::KioskUi>,
    player_osd_text: Option<String>,
}

impl GliumVideoSink {
    /// Reads active output timing at most once per second.
    /// # Errors
    /// Returns a graphics error if a mode change requires a redraw.
    pub fn refresh_output(
        &mut self,
        window: &glium::winit::window::Window,
    ) -> Result<(u32, u32), VideoSinkError> {
        let elapsed = self.last_output_poll.elapsed();
        if elapsed < Duration::from_secs(1)
            || (elapsed < Duration::from_secs(2)
                && self.field_output()
                && self.cadence.is_some()
                && !self.preparation_has_ready())
        {
            // Keep the display query out of the next plane upload's field
            // interval. Still poll output modes while idle or paused.
            return Ok(self.output_pixel_aspect);
        }
        self.last_output_poll = std::time::Instant::now();
        let info = output::current(window);
        if info != self.output_info {
            crate::diagnostic_log!(
                "video active output={:?} connector={:?} raster={:?} scan={:?} frame_hz={:?} field_hz={:?} native_fullscreen={} field_phase=unverified",
                info.name,
                info.composite,
                info.raster,
                info.scan,
                info.frame_rate,
                info.field_rate,
                info.native_fullscreen
            );
            self.output_pixel_aspect = if info.composite.is_some_and(|x| x.0) {
                info.raster
                    .and_then(window::composite_pixel_aspect)
                    .unwrap_or(self.output_pixel_aspect)
            } else {
                (1, 1)
            };
            self.output_info = info;
            self.raster = None;
            if self.cadence.is_some() {
                self.ensure_raster()?;
                self.redraw()?;
            }
        }
        Ok(self.output_pixel_aspect)
    }

    fn field_output(&self) -> bool {
        self.output_info.scan == output::ScanMode::Interlaced && self.output_info.native_fullscreen
    }

    fn viewport(&self, dimensions: (u32, u32)) -> [f32; 4] {
        render::viewport(
            self.config,
            dimensions,
            self.output_pixel_aspect,
            self.field_output(),
        )
    }

    /// Maps a window pointer through the same viewport as the raster and overlays.
    #[must_use]
    pub fn source_point(&self, position: (f64, f64)) -> Option<(f64, f64)> {
        let viewport = dvd_p4_player_core::geometry::Viewport::fit_with_pixel_aspect(
            (self.config.width, self.config.height),
            (
                self.config.display_aspect_num,
                self.config.display_aspect_den,
            ),
            self.framebuffer_dimensions.get(),
            self.output_pixel_aspect,
        )?;
        let viewport = if self.field_output() {
            viewport.field_aligned()
        } else {
            viewport
        };
        viewport.source_point(position.0, position.1)
    }

    fn ensure_raster(&mut self) -> Result<(), VideoSinkError> {
        let dimensions = self
            .probe_dimensions
            .unwrap_or_else(|| self.framebuffer_dimensions.get());
        if self.raster.is_some() && self.raster_dimensions == dimensions {
            return Ok(());
        }
        if dimensions.0 == 0 || dimensions.1 == 0 {
            return Err(VideoSinkError::InvalidConfiguration);
        }
        self.raster = Some(
            Texture2d::with_mipmaps(
                &self.display,
                RawImage2d {
                    data: Cow::Owned(vec![
                        0_u8;
                        dimensions.0 as usize * dimensions.1 as usize * 4
                    ]),
                    width: dimensions.0,
                    height: dimensions.1,
                    format: ClientFormat::U8U8U8U8,
                },
                MipmapsOption::NoMipmap,
            )
            .map_err(backend)?,
        );
        self.raster_dimensions = dimensions;
        if let Some(raster) = &self.raster {
            raster.as_surface().clear_color(0.0, 0.0, 0.0, 1.0);
        }
        // A new target has no retained opposite field. Populate both slots.
        self.render_unit(true)
    }

    #[allow(clippy::cast_precision_loss)]
    fn render_unit(&self, initialize: bool) -> Result<(), VideoSinkError> {
        let Some(state) = self.cadence else {
            return Ok(());
        };
        let Some(raster) = &self.raster else {
            return Ok(());
        };
        let _priority = crate::realtime::PresentationGuard::enter();
        let dimensions = self.raster_dimensions;
        let fields = self.field_output();
        let parity = state.parity();
        let viewport = self.viewport(dimensions);
        let draw = |source_parity: f32, destination_parity: f32| -> Result<(), VideoSinkError> {
            let uniforms = uniform! {
                y_plane: plane_sampler(&self.y.texture, self.sampler_objects),
                cb_plane: plane_sampler(&self.cb.texture, self.sampler_objects),
                cr_plane: plane_sampler(&self.cr.texture, self.sampler_objects),
                chroma_gain: render::chroma_gain(self.config.matrix),
                source_size: [f32::from(self.config.width), f32::from(self.config.height)],
                output_size: [dimensions.0 as f32, dimensions.1 as f32],
                viewport: viewport,
                source_parity: source_parity,
                destination_parity: destination_parity,
                field_samples: state.interlaced_samples(),
            };
            raster
                .as_surface()
                .draw(
                    &self.vertices,
                    self.indices,
                    &self.program,
                    &uniforms,
                    &DrawParameters::default(),
                )
                .map_err(backend)
        };
        if fields && initialize && parity.is_some() {
            draw(0.0, 0.0)?;
            draw(1.0, 1.0)
        } else {
            draw(
                f32::from(parity.unwrap_or(0)),
                if fields {
                    parity.map_or(-1.0, f32::from)
                } else {
                    -1.0
                },
            )
        }
    }

    /// Presents due retained fields against the same media clock as pictures.
    /// # Errors
    /// Returns a graphics error.
    pub fn advance(&mut self, pts_90khz: u64) -> Result<(), VideoSinkError> {
        self.ensure_raster()?;
        if let Some(mut state) = self.cadence
            && state.advance_to(pts_90khz)
        {
            self.cadence = Some(state);
            self.render_unit(false)?;
            self.redraw()?;
        }
        Ok(())
    }

    /// Reserves one native field period for rendering and the blocking swap.
    #[must_use]
    pub fn field_lead_90khz(&self) -> u32 {
        if !self.field_output() {
            return 0;
        }
        self.output_info
            .field_rate
            .and_then(|(num, den)| {
                (num != 0).then(|| u32::try_from((90_000 * den).div_ceil(num)).unwrap_or(u32::MAX))
            })
            .unwrap_or(0)
    }

    /// Active refresh interval, independent of the source picture cadence.
    #[must_use]
    pub fn refresh_period(&self) -> Option<Duration> {
        let (num, den) = self
            .output_info
            .field_rate
            .or(self.output_info.frame_rate)?;
        (num != 0 && den != 0)
            .then(|| Duration::from_nanos(den.saturating_mul(1_000_000_000) / num))
    }

    fn preparation_has_ready(&self) -> bool {
        self.preparation.has_ready()
    }

    /// Discard obsolete uploads without submitting or draining them.
    pub fn retain_prepared(&mut self, wanted: &[Option<VideoFrame>]) {
        self.preparation.retain(wanted);
    }

    pub fn frame_prepared(&self, config: VideoConfig, frame: VideoFrame) -> bool {
        config == self.config && self.preparation.ready(frame)
    }

    /// Admit one upload phase only if it leaves draw and dispatch margin.
    /// Returns false when deferred. This never submits a future picture.
    ///
    /// # Errors
    /// Returns a graphics error or rejects an invalid plane length.
    pub fn prepare_frame_if_room(
        &mut self,
        config: VideoConfig,
        frame: VideoFrame,
        pixels: &[u8],
        deadline: std::time::Instant,
        minimum_draw: Duration,
    ) -> Result<bool, VideoSinkError> {
        if config != self.config || self.preparation.ready(frame) {
            return Ok(false);
        }
        let phase = self.preparation.phase(frame);
        if !preparation::fits(
            deadline.saturating_duration_since(std::time::Instant::now()),
            self.upload_cost[usize::from(phase)].duration(),
            self.draw_cost.get().max(minimum_draw),
        ) {
            return Ok(false);
        }
        self.prepare_frame_step(config, frame, pixels)?;
        Ok(true)
    }

    /// Foreground fallback completes a partial picture without mixing planes.
    ///
    /// # Errors
    /// Returns a graphics error or rejects an invalid plane length.
    pub fn prepare_frame(
        &mut self,
        config: VideoConfig,
        frame: VideoFrame,
        pixels: &[u8],
    ) -> Result<(), VideoSinkError> {
        if config != self.config {
            return Ok(());
        }
        while !self.preparation.ready(frame) {
            self.prepare_frame_step(config, frame, pixels)?;
        }
        Ok(())
    }

    /// Four luma strips then one chroma plane per turn. Input runs between chunks.
    ///
    /// # Errors
    /// Returns a graphics error or rejects an invalid plane length.
    pub fn prepare_frame_step(
        &mut self,
        config: VideoConfig,
        frame: VideoFrame,
        pixels: &[u8],
    ) -> Result<(), VideoSinkError> {
        if config != self.config || self.preparation.ready(frame) {
            return Ok(());
        }
        let ranges = plane_ranges(config, pixels.len())?;
        // Allocate both reusable sets during initial foreground/preroll setup.
        for slot in &mut self.prepared_planes {
            if slot.is_none() {
                let w = u32::from(config.width);
                let h = u32::from(config.height);
                *slot = Some([
                    plane_texture(&self.display, w, h)?,
                    plane_texture(&self.display, w / 2, h / 2)?,
                    plane_texture(&self.display, w / 2, h / 2)?,
                ]);
            }
        }
        let phase = self.preparation.phase(frame);
        let slot = self.preparation.slot(frame);
        let started = std::time::Instant::now();
        let w = u32::from(config.width);
        let h = u32::from(config.height);
        if let Some([y, cb, cr]) = &mut self.prepared_planes[slot] {
            let _priority = crate::realtime::PresentationGuard::enter();
            match phase {
                0..=3 => {
                    let first = h * u32::from(phase) / 4;
                    let end = h * u32::from(phase + 1) / 4;
                    let bytes = &pixels[ranges.y];
                    if first != end {
                        write_plane_rows(
                            y,
                            &bytes[(first * w) as usize..(end * w) as usize],
                            w,
                            end - first,
                            first,
                        );
                    }
                }
                4 => {
                    write_plane(cb, &pixels[ranges.cb], w / 2, h / 2);
                }
                5 => {
                    write_plane(cr, &pixels[ranges.cr], w / 2, h / 2);
                }
                _ => return Err(VideoSinkError::InvalidConfiguration),
            }
        }
        self.upload_cost[usize::from(phase)].observe(started.elapsed());
        self.preparation.finish_phase(slot);
        Ok(())
    }

    /// Submits one due native field before a later picture can replace it.
    /// # Errors
    /// Returns a graphics error.
    pub fn advance_field(&mut self, pts_90khz: u64) -> Result<bool, VideoSinkError> {
        if !self.field_output() {
            return Ok(false);
        }
        if let Some(mut state) = self.cadence
            && state.advance_one(pts_90khz)
        {
            self.cadence = Some(state);
            self.ensure_raster()?;
            self.render_unit(false)?;
            self.redraw()?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Returns the next field or repeated-frame deadline in media ticks.
    #[must_use]
    pub fn next_unit_pts(&self) -> Option<u64> {
        self.cadence.and_then(cadence::CadenceState::next)
    }

    /// Keeps the complete visible picture during local route preparation.
    /// # Errors
    /// Returns a graphics backend error.
    pub fn hold_picture(&mut self) -> Result<(), VideoSinkError> {
        if self.held_image.is_none() && self.raster.is_some() {
            let (width, height) = self.framebuffer_dimensions.get();
            let image = Texture2d::empty(&self.display, width, height).map_err(backend)?;
            self.draw_scene(&mut image.as_surface())?;
            self.held_image = Some(image);
        }
        Ok(())
    }

    /// Drops cadence and retained fields at a discontinuity.
    pub fn flush_cadence(&mut self) {
        self.preparation = preparation::Plan::default();
        self.preroll_cadence = None;
        self.cadence = None;
        self.raster = None;
    }

    /// Allocates fixed-size single-channel textures and the BT.601 conversion
    /// pipeline for one video epoch.
    ///
    /// # Errors
    ///
    /// Returns an error for a noncanonical configuration or if OpenGL resource
    /// creation fails.
    pub fn new(
        display: WindowDisplay,
        config: VideoConfig,
        output_pixel_aspect: (u32, u32),
    ) -> Result<Self, VideoSinkError> {
        validate_config(config)?;
        if output_pixel_aspect.0 == 0 || output_pixel_aspect.1 == 0 {
            return Err(VideoSinkError::InvalidConfiguration);
        }
        let vertices = VertexBuffer::new(
            &display,
            &[
                Vertex {
                    position: [-1.0, -1.0],
                    tex_coord: [0.0, 1.0],
                },
                Vertex {
                    position: [-1.0, 1.0],
                    tex_coord: [0.0, 0.0],
                },
                Vertex {
                    position: [1.0, -1.0],
                    tex_coord: [1.0, 1.0],
                },
                Vertex {
                    position: [1.0, 1.0],
                    tex_coord: [1.0, 0.0],
                },
            ],
        )
        .map_err(backend)?;
        let indices = NoIndices(PrimitiveType::TriangleStrip);
        let (program, blit_program) = render::programs(&display)?;
        let y = plane_texture(&display, u32::from(config.width), u32::from(config.height))?;
        let cb = plane_texture(
            &display,
            u32::from(config.width / 2),
            u32::from(config.height / 2),
        )?;
        let cr = plane_texture(
            &display,
            u32::from(config.width / 2),
            u32::from(config.height / 2),
        )?;
        let dvd_overlay = dvd_overlay::OverlayTexture::new(&display, config)?;
        let sampler_objects = display.get_opengl_version() >= &glium::Version(glium::Api::Gl, 3, 3)
            || display.get_opengl_version() >= &glium::Version(glium::Api::GlEs, 3, 0);
        Ok(Self {
            dvd_overlay,
            framebuffer_dimensions: Cell::new(display.get_framebuffer_dimensions()),
            display,
            config,
            output_pixel_aspect,
            vertices,
            indices,
            program,
            blit_program,
            raster: None,
            held_image: None,
            preroll_cadence: None,
            raster_dimensions: (0, 0),
            probe_dimensions: None,
            output_info: output::OutputInfo::default(),
            last_output_poll: std::time::Instant::now()
                .checked_sub(Duration::from_secs(1))
                .unwrap_or_else(std::time::Instant::now),
            cadence: None,
            sampler_objects,
            prepared_planes: [None, None],
            preparation: preparation::Plan::default(),
            upload_cost: std::array::from_fn(|_| {
                preparation::Estimate::new(Duration::from_millis(2))
            }),
            draw_cost: Cell::new(Duration::from_millis(3)),
            y,
            cb,
            cr,
            overlay: None,
            player_osd: None,
            player_osd_text: None,
        })
    }

    /// Resizes the EGL surface after a compositor configure event.
    pub fn resize(&self, size: (u32, u32)) {
        if size.0 != 0 && size.1 != 0 {
            self.display.resize(size);
            self.framebuffer_dimensions.set(size);
        }
    }

    fn backbuffer(&self) -> Frame {
        // Display::draw queries EGL_WIDTH and EGL_HEIGHT on every frame.
        // Mesa's X11 backend waits for Xorg for each query. The initial size
        // and Winit resize events already supply these physical dimensions.
        Frame::new(
            self.display.get_context().clone(),
            self.framebuffer_dimensions.get(),
        )
    }

    /// Replaces fixed-size plane textures for a later discontinuity epoch.
    ///
    /// # Errors
    ///
    /// Returns an error for a noncanonical configuration or failed texture
    /// allocation.
    pub fn reconfigure(&mut self, config: VideoConfig) -> Result<(), VideoSinkError> {
        validate_config(config)?;
        self.y = plane_texture(
            &self.display,
            u32::from(config.width),
            u32::from(config.height),
        )?;
        self.cb = plane_texture(
            &self.display,
            u32::from(config.width / 2),
            u32::from(config.height / 2),
        )?;
        self.cr = plane_texture(
            &self.display,
            u32::from(config.width / 2),
            u32::from(config.height / 2),
        )?;
        self.dvd_overlay = dvd_overlay::OverlayTexture::new(&self.display, config)?;
        self.config = config;
        self.prepared_planes = [None, None];
        self.preparation = preparation::Plan::default();
        self.preroll_cadence = None;
        self.cadence = None;
        self.raster = None;
        Ok(())
    }
}

impl VideoSink for GliumVideoSink {
    type Error = VideoSinkError;

    fn reconfigure(&mut self, config: VideoConfig) -> Result<(), Self::Error> {
        Self::reconfigure(self, config)
    }

    fn set_dvd_overlay(&mut self, pixels: &[u8]) -> Result<(), Self::Error> {
        Self::set_dvd_overlay(self, pixels)
    }

    fn present(&mut self, frame: VideoFrame, pixels: &[u8]) -> Result<(), Self::Error> {
        self.present_cadenced(frame, pixels, cadence::wire_cadence(frame))
    }
}

impl GliumVideoSink {
    /// Executes the first GPU draw with black pixels before the media clock starts.
    /// Keeps allocated textures and compiled programs, but no active cadence.
    /// # Errors
    /// Returns an error for invalid frame metadata or graphics work.
    pub fn warm_up(
        &mut self,
        frame: VideoFrame,
        cadence: dvd_p4_mpeg2::PresentationCadence,
    ) -> Result<(), VideoSinkError> {
        let length = self
            .config
            .frame_bytes()
            .map_err(|_| VideoSinkError::InvalidConfiguration)?;
        let mut black = vec![128; length as usize];
        let planes = plane_ranges(self.config, black.len())?;
        black[planes.y].fill(16);
        self.present_cadenced(frame, &black, cadence)?;
        self.cadence = None;
        Ok(())
    }

    /// Uploads one reconstructed picture and retains its complete output cadence.
    /// # Errors
    /// Returns an error for invalid cadence, frame metadata, or graphics work.
    pub fn present_cadenced(
        &mut self,
        frame: VideoFrame,
        pixels: &[u8],
        cadence: dvd_p4_mpeg2::PresentationCadence,
    ) -> Result<(), VideoSinkError> {
        if let Some(state) = self.preroll_cadence.take()
            && state.frame == frame
            && state.cadence == cadence
        {
            self.cadence = Some(state);
            self.held_image = None;
            return self.redraw();
        }
        self.stage_picture(frame, pixels, cadence, true)?;
        self.held_image = None;
        self.redraw()
    }

    /// Prepares the first timed field without replacing the visible picture.
    /// A paused preview prepares both fields.
    /// # Errors
    /// Returns a graphics backend or frame validation error.
    pub fn preroll(
        &mut self,
        frame: VideoFrame,
        pixels: &[u8],
        cadence: dvd_p4_mpeg2::PresentationCadence,
        paused: bool,
    ) -> Result<(), VideoSinkError> {
        self.ensure_raster()?;
        if let (Some(held), Some(raster)) = (&self.held_image, &self.raster) {
            self.copy_image(held, &mut raster.as_surface())?;
        }
        self.stage_picture(frame, pixels, cadence, paused)?;
        // Finish allocation, uploads, and shader work before releasing audio.
        self.display.finish();
        self.preroll_cadence = self.cadence.take();
        Ok(())
    }

    fn stage_picture(
        &mut self,
        frame: VideoFrame,
        pixels: &[u8],
        cadence: dvd_p4_mpeg2::PresentationCadence,
        preview: bool,
    ) -> Result<(), VideoSinkError> {
        let state = cadence::CadenceState {
            frame,
            cadence,
            unit: 0,
        };
        if state.count() == 0
            || state.count() > 3
            || frame.duration_90khz < u32::from(state.count())
        {
            return Err(VideoSinkError::InvalidConfiguration);
        }
        if frame.epoch != self.config.epoch {
            return Err(VideoSinkError::StaleEpoch {
                expected: self.config.epoch,
                actual: frame.epoch,
            });
        }
        let expected = self
            .config
            .frame_bytes()
            .map_err(|_| VideoSinkError::InvalidConfiguration)?;
        if frame.data_len != expected || usize::try_from(expected).ok() != Some(pixels.len()) {
            return Err(VideoSinkError::InvalidFrameLength {
                expected,
                actual: pixels.len(),
            });
        }
        if !self.preparation.ready(frame) {
            self.prepare_frame(self.config, frame, pixels)?;
        }
        let slot = self.preparation.consume(frame);
        if let Some([y, cb, cr]) = &mut self.prepared_planes[slot] {
            std::mem::swap(&mut self.y, y);
            std::mem::swap(&mut self.cb, cb);
            std::mem::swap(&mut self.cr, cr);
        }

        let initialize = preview && self.cadence.is_none();
        if initialize {
            crate::diagnostic_log!(
                "video source cadence={cadence:?} output_scan={:?} render_fields={} field_phase=unverified",
                self.output_info.scan,
                self.field_output()
            );
        }
        self.cadence = Some(state);
        self.ensure_raster()?;
        // Initialize both field slots after a flush or resize. Later pictures
        // update only their first field and retain the other slot.
        if self.raster_dimensions == (0, 0) {
            return Err(VideoSinkError::InvalidConfiguration);
        }
        self.render_unit(initialize)
    }
}

impl GliumVideoSink {
    /// Redraws the retained textures after a resize or exposure event.
    ///
    /// # Errors
    /// Returns a graphics backend error.
    pub fn redraw(&self) -> Result<(), VideoSinkError> {
        let estimate_start = std::time::Instant::now();
        let _priority = crate::realtime::PresentationGuard::enter();
        let mut target = self.backbuffer();
        if let Some(held) = &self.held_image {
            self.copy_image(held, &mut target)?;
        } else if self.preroll_cadence.is_some() {
            target.clear_color(0.0, 0.0, 0.0, 1.0);
        } else {
            self.draw_scene(&mut target)?;
        }
        self.draw_cost.set(
            estimate_start
                .elapsed()
                .max(self.draw_cost.get().mul_f64(0.98)),
        );
        target.finish().map_err(backend)
    }

    fn copy_image(
        &self,
        image: &Texture2d,
        target: &mut impl Surface,
    ) -> Result<(), VideoSinkError> {
        // Use the GLES 2 shader path; framebuffer blits are not portable there.
        target
            .draw(
                &self.vertices,
                self.indices,
                &self.blit_program,
                &uniform! {
                    raster: plane_sampler(image, self.sampler_objects),
                    dvd_overlay: plane_sampler(&self.dvd_overlay.texture, self.sampler_objects),
                    composite_overlay: false,
                    output_size: [1.0_f32, 1.0], source_size: [1.0_f32, 1.0],
                    viewport: [0.0_f32, 0.0, 1.0, 1.0],
                },
                &DrawParameters::default(),
            )
            .map_err(backend)
    }

    #[allow(clippy::cast_precision_loss)]
    fn draw_scene(&self, target: &mut impl Surface) -> Result<(), VideoSinkError> {
        let dimensions = target.get_dimensions();
        target.clear_color(0.0, 0.0, 0.0, 1.0);
        let Some(raster) = &self.raster else {
            return Ok(());
        };
        let viewport = self.viewport(dimensions);
        let uniforms = uniform! {
            raster: plane_sampler(raster, self.sampler_objects),
            composite_overlay: true,
            dvd_overlay: plane_sampler(&self.dvd_overlay.texture, self.sampler_objects),
            output_size: [dimensions.0 as f32, dimensions.1 as f32],
            source_size: [f32::from(self.config.width), f32::from(self.config.height)],
            viewport: viewport,
        };
        target
            .draw(
                &self.vertices,
                self.indices,
                &self.blit_program,
                &uniforms,
                &DrawParameters::default(),
            )
            .map_err(backend)?;
        if self.player_osd_text.is_some()
            && let Some(osd) = &self.player_osd
        {
            osd.draw(target, 0.0, self.output_pixel_aspect)?;
        }
        if let Some(overlay) = &self.overlay {
            overlay.draw(target, dimensions)?;
        }
        Ok(())
    }

    /// Uploads a DVD-coordinate RGBA overlay. It shares the video viewport.
    /// # Errors
    /// Returns an error for invalid dimensions or failed texture allocation.
    pub fn set_dvd_overlay(&mut self, pixels: &[u8]) -> Result<(), VideoSinkError> {
        self.update_dvd_overlay(pixels).map(|_| ())
    }

    /// Writes the bounds of changed pixels and returns the RGBA payload size.
    /// # Errors
    /// Returns an error when the canvas size differs from the texture size.
    pub fn update_dvd_overlay(&mut self, pixels: &[u8]) -> Result<usize, VideoSinkError> {
        self.dvd_overlay.update(pixels)
    }

    /// Compares and uploads only the supplied damage bounds in a native canvas.
    /// The caller must include both erased and newly painted pixels.
    /// # Errors
    /// Rejects invalid dimensions or damage outside the texture.
    pub fn update_dvd_overlay_region(
        &mut self,
        pixels: &[u8],
        damage: Option<dvd_p4_companion_protocol::overlay::OverlayRect>,
    ) -> Result<usize, VideoSinkError> {
        self.dvd_overlay.update_region(pixels, damage)
    }

    /// Updates kiosk transport text without an extra video swap.
    /// # Errors
    /// Returns a font or graphics error.
    pub fn set_player_osd(&mut self, text: Option<&str>) -> Result<bool, VideoSinkError> {
        if self.player_osd_text.as_deref() == text {
            return Ok(false);
        }
        if let Some(text) = text {
            if self.player_osd.is_none() {
                self.player_osd = Some(crate::kiosk_ui::KioskUi::new(&self.display)?);
            }
            if let Some(osd) = &mut self.player_osd {
                osd.update(&self.display, crate::kiosk_ui::Screen::Playback, text, 0)?;
            }
        }
        self.player_osd_text = text.map(str::to_owned);
        Ok(true)
    }

    /// Sets a short ASCII playback notice. Empty text removes the notice.
    ///
    /// # Errors
    /// Returns a graphics backend error.
    pub fn set_overlay(&mut self, text: &str) -> Result<(), VideoSinkError> {
        if text.is_empty() && self.overlay.is_none() {
            return Ok(());
        }
        self.overlay = if text.is_empty() {
            None
        } else {
            Some(crate::overlay::Overlay::new(&self.display, text)?)
        };
        self.redraw()
    }

    /// Clears the surface while a new local selection is loading.
    ///
    /// # Errors
    /// Returns a graphics backend error.
    pub fn clear(&self) -> Result<(), VideoSinkError> {
        let mut target = self.backbuffer();
        target.clear_color(0.0, 0.0, 0.0, 1.0);
        target.finish().map_err(backend)
    }
}

/// Opens a window and displays a deterministic YUV colour-bar frame briefly.
///
/// This is a deployment probe for window creation, EGL/GLES, plane upload,
/// shader conversion, and buffer presentation. It exits automatically.
///
/// # Errors
///
/// Returns an error when the window/event loop or renderer cannot be created or
/// the frame cannot be presented.
pub fn run_video_probe(duration: Duration) -> Result<(), VideoSinkError> {
    use glium::winit::{
        event::{Event, WindowEvent},
        event_loop::{ControlFlow, EventLoop},
    };

    let event_loop = EventLoop::builder()
        .build()
        .map_err(|error| VideoSinkError::Backend(error.to_string()))?;
    let (window, display, output_pixel_aspect) =
        create_window(&event_loop, "dvd-p4 video probe", (800, 600))?;
    let config = probe_config();
    let frame = VideoFrame {
        epoch: config.epoch,
        pts_90khz: 0,
        duration_90khz: 3_003,
        data_len: config
            .frame_bytes()
            .map_err(|_| VideoSinkError::InvalidConfiguration)?,
        picture_flags: VideoFrame::PROGRESSIVE_FRAME,
    };
    let pixels = probe_frame(config)?;
    let mut sink = GliumVideoSink::new(display, config, output_pixel_aspect)?;
    let deadline = std::time::Instant::now() + duration;
    let mut presented = false;
    let failure = std::rc::Rc::new(std::cell::RefCell::new(None));
    let loop_failure = std::rc::Rc::clone(&failure);

    #[allow(deprecated)]
    event_loop
        .run(move |event, target| {
            target.set_control_flow(ControlFlow::WaitUntil(deadline));
            match event {
                Event::WindowEvent { event, .. } => match event {
                    WindowEvent::CloseRequested => target.exit(),
                    WindowEvent::Resized(size) => sink.resize((size.width, size.height)),
                    WindowEvent::RedrawRequested if !presented => {
                        if let Err(error) = sink
                            .refresh_output(&window)
                            .and_then(|_| probe_fields::verify(&mut sink, frame))
                            .and_then(|()| sink.present(frame, &pixels))
                        {
                            crate::diagnostic_log!("video probe presentation failed: {error}");
                            *loop_failure.borrow_mut() = Some(error);
                            target.exit();
                        }
                        presented = true;
                    }
                    _ => {}
                },
                Event::AboutToWait if std::time::Instant::now() >= deadline => target.exit(),
                Event::AboutToWait => window.request_redraw(),
                _ => {}
            }
        })
        .map_err(|error| VideoSinkError::Backend(error.to_string()))?;
    let error = failure.borrow_mut().take();
    error.map_or(Ok(()), Err)
}

/// Bounded command sent from the link/session worker to the main-thread video
/// event loop.
pub enum VideoCommand {
    /// Shows or clears a rejected DVD action notice.
    UnsupportedNotice(bool),
    /// Selects the displayed caption memory without changing playback state.
    Captions(CaptionChannel),
    /// Holds normal subtitles off or on; forced overlays remain visible.
    Subtitles(bool),
    /// Replace the DVD overlay on the most recently displayed menu picture.
    MenuOverlay {
        epoch: u32,
        pixels: Vec<u8>,
        forced: bool,
    },
    /// Create or replace the renderer for a discontinuity epoch.
    Configure(VideoConfig),
    /// Discard queued frames before the presentation clock enters `epoch`.
    Flush(u32),
    /// Present a complete credited frame at an optional presentation-clock deadline,
    /// or release it unshown once `drop_after_ns` has passed.
    Frame {
        frame: VideoFrame,
        pixels: Vec<u8>,
        captions: Option<CaptionScreens>,
        overlay: Vec<u8>,
        deadline_ns: Option<u64>,
        drop_after_ns: u64,
        target_ns: i128,
        ready_headroom_us: Option<i64>,
        audio_queue_frames: Option<u32>,
        pause_offset_ns: u64,
        clock: Arc<dyn VideoTiming>,
    },
    /// End the event loop after draining, or immediately on a fatal session.
    End { drain: bool },
}

/// Feedback returned to the session worker by the presentation loop.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VideoFeedback {
    /// Configuration succeeded and initial credit may be granted.
    Configured(u32),
    /// All queued frames from the preceding epoch have been discarded.
    Flushed(u32),
    /// One frame allocation became reusable.
    Released { epoch: u32, frames: u32 },
    /// All accepted frames have reached a presentation boundary.
    Drained,
    /// The user closed the window or pressed Escape.
    Closed,
    /// The display backend failed or the user closed the window.
    Failed(String),
}

/// Decimal menu input is submitted with Enter. Other keys clear the entry.
#[derive(Default)]
pub struct MenuNumberEntry(Option<u16>);

pub enum MenuNumberInput {
    Other,
    Pending,
    Submit(u16),
}

impl MenuNumberEntry {
    pub fn clear(&mut self) {
        self.0 = None;
    }
    pub fn input(&mut self, key: &glium::winit::keyboard::Key) -> MenuNumberInput {
        use glium::winit::keyboard::{Key, NamedKey};
        if let Key::Character(text) = key
            && text.len() == 1
            && text.as_bytes()[0].is_ascii_digit()
        {
            // An overlong entry stays invalid until submitted or cleared.
            self.0 = Some(
                self.0
                    .unwrap_or(0)
                    .saturating_mul(10)
                    .saturating_add(u16::from(text.as_bytes()[0] - b'0')),
            );
            return MenuNumberInput::Pending;
        }
        if *key == Key::Named(NamedKey::Enter)
            && let Some(number) = self.0.take()
        {
            return MenuNumberInput::Submit(number);
        }
        self.clear();
        MenuNumberInput::Other
    }
}

fn proxy_key_input(
    key: &glium::winit::keyboard::Key,
    captions: CaptionChannel,
    subtitles: bool,
    number_entry: &mut MenuNumberEntry,
) -> Option<ProxyControl> {
    use glium::winit::keyboard::{Key, NamedKey};

    match number_entry.input(key) {
        MenuNumberInput::Pending => return None,
        MenuNumberInput::Submit(number) => {
            return (1..=291)
                .contains(&number)
                .then_some(ProxyControl::Nav(NavAction::Numeric(number)));
        }
        MenuNumberInput::Other => {}
    }

    match key {
        Key::Named(NamedKey::Space) => Some(ProxyControl::TogglePause),
        Key::Named(NamedKey::ArrowLeft) => Some(ProxyControl::Nav(NavAction::Left)),
        Key::Named(NamedKey::ArrowRight) => Some(ProxyControl::Nav(NavAction::Right)),
        Key::Named(NamedKey::ArrowUp) => Some(ProxyControl::Nav(NavAction::Up)),
        Key::Named(NamedKey::ArrowDown) => Some(ProxyControl::Nav(NavAction::Down)),
        Key::Named(NamedKey::Home) => Some(ProxyControl::FirstChapter),
        Key::Named(NamedKey::Enter) => Some(ProxyControl::Nav(NavAction::Activate)),
        Key::Character(text) if text.eq_ignore_ascii_case("m") => {
            Some(ProxyControl::Nav(NavAction::RootMenu))
        }
        Key::Character(text) if text.eq_ignore_ascii_case("j") => {
            Some(ProxyControl::SeekBySeconds(if text.as_str() == "J" {
                -60
            } else {
                -10
            }))
        }
        Key::Character(text) if text.eq_ignore_ascii_case("l") => {
            Some(ProxyControl::SeekBySeconds(if text.as_str() == "L" {
                60
            } else {
                10
            }))
        }
        Key::Character(text) if text.eq_ignore_ascii_case("r") => {
            Some(ProxyControl::RestartChapter)
        }
        Key::Character(text) if text.eq_ignore_ascii_case("a") => Some(ProxyControl::NextAudio),
        Key::Character(text) if text.eq_ignore_ascii_case("s") => Some(ProxyControl::NextSubtitle),
        Key::Character(text) if text.eq_ignore_ascii_case("t") => {
            Some(PlayerCommand::Subtitles(!subtitles).into())
        }
        Key::Character(text) if text.eq_ignore_ascii_case("c") => {
            Some(PlayerCommand::Captions(captions.next()).into())
        }
        _ => None,
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn proxy_pointer_input(
    position: (f64, f64),
    config: VideoConfig,
    framebuffer: (u32, u32),
    output_pixel_aspect: (u32, u32),
    field_output: bool,
    activate: bool,
) -> Option<ProxyControl> {
    let viewport = dvd_p4_player_core::geometry::Viewport::fit_with_pixel_aspect(
        (config.width, config.height),
        (config.display_aspect_num, config.display_aspect_den),
        framebuffer,
        output_pixel_aspect,
    )?;
    let viewport = if field_output {
        viewport.field_aligned()
    } else {
        viewport
    };
    let (x, y) = viewport.source_point(position.0, position.1)?;
    Some(ProxyControl::Nav(NavAction::Point {
        x: x.floor() as u16,
        y: y.floor() as u16,
        activate,
    }))
}

/// Runs the production video event loop on the process main thread.
///
/// # Errors
///
/// Returns an error if Winit cannot initialize or run its event loop. Renderer
/// failures are also reported through `feedback` so the link worker can tear
/// down the protocol session.
#[allow(clippy::too_many_lines)]
pub fn run_video_session(
    commands: mpsc::Receiver<VideoCommand>,
    feedback: mpsc::SyncSender<VideoFeedback>,
    controls: mpsc::SyncSender<ProxyControl>,
) -> Result<(), VideoSinkError> {
    use glium::winit::{
        event::{Event, WindowEvent},
        event_loop::{ControlFlow, EventLoop},
    };

    let event_loop = EventLoop::builder()
        .build()
        .map_err(|error| VideoSinkError::Backend(error.to_string()))?;
    let (window, display, output_pixel_aspect) = create_window(&event_loop, "dvd-p4", (960, 720))?;
    let mut display = Some(display);
    let mut sink: Option<GliumVideoSink> = None;
    let mut queued = VecDeque::new();
    let mut ending = false;
    let mut presented_frames = 0_u64;
    let mut dropped_frames = 0_u64;
    let mut display_window_start = std::time::Instant::now();
    let mut display_window_presented = 0_u32;
    let mut display_window_dropped = 0_u32;
    let mut headroom = HeadroomWindow::default();
    let mut late_streak = false;
    let mut caption_channel = CaptionChannel::OFF;
    let mut last_captions = None;
    let mut last_overlay = Vec::new();
    let mut last_overlay_forced = false;
    let mut pending_menu_overlay: Option<(u32, Vec<u8>, bool)> = None;
    let mut cursor = None;
    let mut cursor_visibility = CursorVisibility::default();
    let mut number_entry = MenuNumberEntry::default();
    let mut pending_controls = VecDeque::with_capacity(8);
    let mut subtitles_enabled = true;
    let mut last_caption_pts = 0;
    let mut presentation_gate = None;
    let mut active_timing: Option<(VideoFrame, Arc<dyn VideoTiming>, u64, i128)> = None;

    #[allow(deprecated)]
    event_loop
        .run(move |event, target| {
            cursor_visibility.handle_event(&window, &event);
            target.set_control_flow(ControlFlow::WaitUntil(
                std::time::Instant::now() + Duration::from_millis(10),
            ));
            match event {
                Event::WindowEvent {
                    event: WindowEvent::CloseRequested,
                    ..
                } => {
                    send_feedback(&feedback, VideoFeedback::Closed);
                    target.exit();
                }
                Event::WindowEvent {
                    event: WindowEvent::Resized(size),
                    ..
                } => {
                    if let Some(renderer) = &sink {
                        renderer.resize((size.width, size.height));
                    }
                }
                Event::WindowEvent {
                    event: WindowEvent::CursorMoved { position, .. },
                    ..
                } => {
                    number_entry.clear();
                    cursor = Some((position.x, position.y));
                    if pending_controls.is_empty()
                        && let Some(renderer) = &sink
                        && let Some(command) = proxy_pointer_input(
                            (position.x, position.y),
                            renderer.config,
                            (window.inner_size().width, window.inner_size().height),
                            renderer.output_pixel_aspect,
                            renderer.field_output(),
                            false,
                        )
                    {
                        let _ = controls.try_send(command);
                    }
                }
                Event::WindowEvent {
                    event: WindowEvent::MouseInput { state, button, .. },
                    ..
                } if state == glium::winit::event::ElementState::Pressed
                    && button == glium::winit::event::MouseButton::Left =>
                {
                    number_entry.clear();
                    if let (Some(position), Some(renderer)) = (cursor, &sink)
                        && let Some(command) = proxy_pointer_input(
                            position,
                            renderer.config,
                            (window.inner_size().width, window.inner_size().height),
                            renderer.output_pixel_aspect,
                            renderer.field_output(),
                            true,
                        )
                        && (!pending_controls.is_empty() || controls.try_send(command).is_err())
                        && pending_controls.len() < 8
                    {
                        pending_controls.push_back(command);
                    }
                }
                Event::WindowEvent {
                    event: WindowEvent::KeyboardInput { event, .. },
                    ..
                } if event.state == glium::winit::event::ElementState::Pressed && !event.repeat => {
                    if event.logical_key
                        == glium::winit::keyboard::Key::Named(
                            glium::winit::keyboard::NamedKey::Escape,
                        )
                    {
                        send_feedback(&feedback, VideoFeedback::Closed);
                        target.exit();
                        return;
                    }
                    let Some(command) =
                        proxy_key_input(&event.logical_key, caption_channel, subtitles_enabled, &mut number_entry)
                    else {
                        return;
                    };
                    // The renderer changes after the engine accepts the request.
                    if (!pending_controls.is_empty() || controls.try_send(command).is_err())
                        && pending_controls.len() < 8
                    {
                        pending_controls.push_back(command);
                    }
                }
                Event::AboutToWait => {
                    if let Some(renderer) = &mut sink
                        && let Err(error) = renderer.refresh_output(&window)
                    {
                        send_feedback(&feedback, VideoFeedback::Failed(error.to_string()));
                        target.exit(); return;
                    }
                    while let Some(command) = pending_controls.front().copied() {
                        if controls.try_send(command).is_err() {
                            break;
                        }
                        pending_controls.pop_front();
                    }
                    loop {
                        let command = match commands.try_recv() {
                            Ok(command) => command,
                            Err(mpsc::TryRecvError::Empty) => break,
                            Err(mpsc::TryRecvError::Disconnected) => {
                                target.exit();
                                return;
                            }
                        };
                        match command {
                            VideoCommand::Flush(epoch) => {
                                crate::diagnostic_log!(
                                    "video flush next_epoch={epoch} queued={} presented={presented_frames} dropped={dropped_frames}",
                                    queued.len()
                                );
                                number_entry.clear();
                                queued.clear();
                                active_timing = None;
                                if let Some(renderer) = &mut sink { renderer.flush_cadence(); }
                                headroom.clear();
                                pending_menu_overlay = None;
                                send_feedback(&feedback, VideoFeedback::Flushed(epoch));
                            }
                            VideoCommand::MenuOverlay {
                                epoch,
                                pixels,
                                forced,
                            } => {
                                pending_menu_overlay = Some((epoch, pixels, forced));
                            }
                            VideoCommand::UnsupportedNotice(unsupported) => {
                                if let Some(renderer) = &mut sink
                                    && let Err(error) = renderer.set_overlay(if unsupported { "Unsupported DVD action" } else { "" })
                                {
                                    send_feedback(&feedback, VideoFeedback::Failed(error.to_string()));
                                    target.exit();
                                    return;
                                }
                            }
                            VideoCommand::Subtitles(enabled) => {
                                subtitles_enabled = enabled;
                                if let Some(renderer) = &mut sink
                                    && let Err(error) = apply_proxy_captions(
                                        renderer,
                                        last_captions.as_ref(),
                                        &last_overlay,
                                        caption_channel,
                                        last_caption_pts,
                                        subtitles_enabled,
                                        last_overlay_forced,
                                    )
                                    .and_then(|()| renderer.redraw())
                                {
                                    send_feedback(
                                        &feedback,
                                        VideoFeedback::Failed(error.to_string()),
                                    );
                                    target.exit();
                                    return;
                                }
                            }
                            VideoCommand::Captions(channel) => {
                                caption_channel = channel;
                                if let Some(renderer) = &mut sink
                                    && let Err(error) = apply_proxy_captions(
                                        renderer,
                                        last_captions.as_ref(),
                                        &last_overlay,
                                        caption_channel,
                                        last_caption_pts,
                                        subtitles_enabled,
                                        last_overlay_forced,
                                    )
                                    .and_then(|()| renderer.redraw())
                                {
                                    send_feedback(
                                        &feedback,
                                        VideoFeedback::Failed(error.to_string()),
                                    );
                                    target.exit();
                                    return;
                                }
                            }
                            VideoCommand::Configure(config) => {
                                active_timing = None;
                                display_window_start = std::time::Instant::now();
                                display_window_presented = 0;
                                display_window_dropped = 0;
                                headroom.clear();
                                presentation_gate = Some(VideoGate::new(config.epoch));
                                last_captions = None;
                                last_overlay.clear();
                                last_overlay_forced = false;
                                pending_menu_overlay = None;
                                last_caption_pts = 0;
                                queued.clear();
                                let result = if let Some(renderer) = &mut sink {
                                    renderer.reconfigure(config)
                                } else if let Some(initial_display) = display.take() {
                                    GliumVideoSink::new(
                                        initial_display,
                                        config,
                                        output_pixel_aspect,
                                    )
                                    .map(|renderer| {
                                        sink = Some(renderer);
                                    })
                                } else {
                                    Err(VideoSinkError::Backend("video display was lost".into()))
                                };
                                // Allocate the existing output target before the first
                                // picture deadline. Its contents are initialized by that
                                // picture, including both rows of interlaced output.
                                let result = result.and_then(|()| {
                                    if let Some(renderer) = &mut sink {
                                        renderer.refresh_output(&window)?;
                                        renderer.ensure_raster()?;
                                    }
                                    Ok(())
                                });
                                match result {
                                    Ok(()) => send_feedback(
                                        &feedback,
                                        VideoFeedback::Configured(config.epoch),
                                    ),
                                    Err(error) => {
                                        send_feedback(
                                            &feedback,
                                            VideoFeedback::Failed(error.to_string()),
                                        );
                                        target.exit();
                                        return;
                                    }
                                }
                            }
                            VideoCommand::Frame {
                                overlay,
                                captions,
                                frame,
                                pixels,
                                deadline_ns,
                                drop_after_ns,
                                target_ns,
                                ready_headroom_us,
                                audio_queue_frames,
                                pause_offset_ns,
                                clock,
                            } => {
                                pending_menu_overlay = None;
                                queued.push_back(ScheduledFrame {
                                    overlay,
                                    captions,
                                    frame,
                                    pixels,
                                    deadline_ns,
                                    drop_after_ns,
                                    target_ns,
                                    ready_headroom_us,
                                    audio_queue_frames,
                                    pause_offset_ns,
                                    clock,
                                });
                            }
                            VideoCommand::End { drain } => {
                                if drain {
                                    ending = true;
                                } else {
                                    target.exit();
                                    return;
                                }
                            }
                        }
                    }

                    let mut presented = false;
                    while let Some(front) = queued.front_mut() {
                        let Some(gate) = presentation_gate.as_mut() else {
                            send_feedback(
                                &feedback,
                                VideoFeedback::Failed("video before gate configuration".into()),
                            );
                            target.exit();
                            return;
                        };
                        if front.clock.is_buffering() {
                            break;
                        }
                        let permit = gate.permit(front.frame.epoch, front.clock.is_paused());
                        let preview = match permit {
                            Ok(VideoPermit::Hold) => break,
                            Ok(VideoPermit::Preview) => true,
                            Ok(VideoPermit::Timed) => false,
                            Err(error) => {
                                send_feedback(
                                    &feedback,
                                    VideoFeedback::Failed(format!("video gate: {error:?}")),
                                );
                                target.exit();
                                return;
                            }
                        };
                        if !preview
                            && let Some(observation) = front.clock.presentation_clock()
                            && let Err(error) = front.retime(observation) {
                            send_feedback(&feedback, VideoFeedback::Failed(format!("video clock: {error:?}")));
                            target.exit();
                            return;
                        }
                        let pause_shift = front
                            .clock
                            .pause_offset_ns()
                            .saturating_sub(front.pause_offset_ns);
                        let remaining = front.deadline_ns.map_or(Duration::ZERO, |deadline| {
                            front
                                .clock
                                .remaining_until(deadline.saturating_add(pause_shift))
                        });
                        if !preview && !remaining.is_zero() {
                            target.set_control_flow(ControlFlow::WaitUntil(
                                std::time::Instant::now() + remaining.min(Duration::from_millis(5)),
                            ));
                            break;
                        }
                        let Some(scheduled) = queued.pop_front() else {
                            break;
                        };
                        let frame_period_us =
                            i64::from(scheduled.frame.duration_90khz) * 1_000_000 / 90_000;
                        let ready_us = if !preview && pause_shift == 0 {
                            scheduled.ready_headroom_us
                        } else {
                            None
                        };
                        let timed = ready_us.is_some();
                        if let Some(ready_us) = ready_us {
                            headroom.ready.record(
                                ready_us,
                                scheduled.frame.pts_90khz,
                                frame_period_us,
                            );
                            if let Some(queued_frames) = scheduled.audio_queue_frames {
                                headroom.audio_queue_min =
                                    headroom.audio_queue_min.min(queued_frames);
                            }
                        }
                        let released = VideoFeedback::Released {
                            epoch: scheduled.frame.epoch,
                            frames: 1,
                        };
                        if !preview
                            && scheduled
                                .clock
                                .remaining_until(
                                    scheduled.drop_after_ns.saturating_add(pause_shift),
                                )
                                .is_zero()
                        {
                            dropped_frames = dropped_frames.saturating_add(1);
                            display_window_dropped = display_window_dropped.saturating_add(1);
                            if !late_streak {
                                late_streak = true;
                                crate::diagnostic_log!(
                                    "video late streak begins epoch={} pts_90khz={} queued={}",
                                    scheduled.frame.epoch,
                                    scheduled.frame.pts_90khz,
                                    queued.len()
                                );
                            }
                            log_video_outcomes(presented_frames, dropped_frames);
                            send_feedback(&feedback, released);
                            continue;
                        }
                        let result = sink.as_mut().ok_or_else(|| {
                            VideoSinkError::Backend("video frame before configuration".into())
                        });
                        let target_ns = scheduled.target_ns + i128::from(pause_shift);
                        if timed {
                            headroom.render_start.record(
                                signed_headroom_us(target_ns, scheduled.clock.monotonic_now_ns()),
                                scheduled.frame.pts_90khz,
                                frame_period_us,
                            );
                        }
                        let started = std::time::Instant::now();
                        let outcome = result.and_then(|renderer| {
                            renderer.refresh_output(&window)?;
                            let forced =
                                scheduled.frame.picture_flags & VideoFrame::FORCED_DVD_OVERLAY != 0;
                            let changed = last_overlay_forced != forced
                                || last_overlay != scheduled.overlay
                                || (caption_channel != CaptionChannel::OFF
                                    && (last_captions != scheduled.captions
                                        || (last_caption_pts / 45_000)
                                            != (scheduled.frame.pts_90khz / 45_000)));
                            last_overlay_forced = forced;
                            last_overlay = scheduled.overlay;
                            last_captions = scheduled.captions;
                            last_caption_pts = scheduled.frame.pts_90khz;
                            if changed {
                                apply_proxy_captions(
                                    renderer,
                                    last_captions.as_ref(),
                                    &last_overlay,
                                    caption_channel,
                                    last_caption_pts,
                                    subtitles_enabled,
                                    last_overlay_forced,
                                )?;
                            }
                            renderer.present(scheduled.frame, &scheduled.pixels)
                        });
                        let took = started.elapsed();
                        if took >= Duration::from_millis(100) {
                            crate::diagnostic_log!("video present took {}ms", took.as_millis());
                        }
                        match outcome {
                            Ok(()) => {
                                active_timing = Some((scheduled.frame, Arc::clone(&scheduled.clock), scheduled.pause_offset_ns, scheduled.target_ns));
                                if timed {
                                    headroom.render_done.record(
                                        signed_headroom_us(
                                            target_ns,
                                            scheduled.clock.monotonic_now_ns(),
                                        ),
                                        scheduled.frame.pts_90khz,
                                        frame_period_us,
                                    );
                                }
                                if late_streak {
                                    late_streak = false;
                                    crate::diagnostic_log!(
                                        "video late streak ends epoch={} pts_90khz={}",
                                        scheduled.frame.epoch, scheduled.frame.pts_90khz
                                    );
                                }
                                if let Err(error) = gate.presented(scheduled.frame.epoch) {
                                    send_feedback(
                                        &feedback,
                                        VideoFeedback::Failed(format!("video gate: {error:?}")),
                                    );
                                    target.exit();
                                    return;
                                }
                                presented_frames = presented_frames.saturating_add(1);
                                display_window_presented =
                                    display_window_presented.saturating_add(1);
                                log_video_outcomes(presented_frames, dropped_frames);
                                send_feedback(&feedback, released);
                                presented = true;
                                break;
                            }
                            Err(error) => {
                                send_feedback(&feedback, VideoFeedback::Failed(error.to_string()));
                                target.exit();
                                return;
                            }
                        }
                    }
                    if !presented && let Some(renderer) = &mut sink
                        && let Some((frame, clock, pause_offset, target_ns)) = &active_timing
                        && !clock.is_paused()
                    {
                            let shifted = *target_ns + i128::from(clock.pause_offset_ns().saturating_sub(*pause_offset));
                            let elapsed = (i128::from(clock.monotonic_now_ns()) - shifted).max(0);
                            let pts = frame.pts_90khz.saturating_add(u64::try_from(elapsed * 90_000 / 1_000_000_000).unwrap_or(u64::MAX));
                            if let Err(error) = renderer.advance(pts) {
                                send_feedback(&feedback, VideoFeedback::Failed(error.to_string()));
                                target.exit(); return;
                            }
                    }
                    if queued.is_empty()
                        && let Some((epoch, pixels, forced)) = pending_menu_overlay.take()
                        && let Some(renderer) = &mut sink
                        && renderer.config.epoch == epoch
                    {
                        last_overlay = pixels;
                        last_overlay_forced = forced;
                        if let Err(error) = apply_proxy_captions(
                            renderer,
                            last_captions.as_ref(),
                            &last_overlay,
                            caption_channel,
                            last_caption_pts,
                            subtitles_enabled,
                            last_overlay_forced,
                        )
                        .and_then(|()| renderer.redraw())
                        {
                            send_feedback(&feedback, VideoFeedback::Failed(error.to_string()));
                            target.exit();
                            return;
                        }
                    }
                    let mut pending_unit = false;
                    if let (Some(renderer), Some((frame, clock, pause_offset, target_ns))) = (&sink, &active_timing)
                        && let Some(pts) = renderer.next_unit_pts()
                    {
                        pending_unit = true;
                        if !clock.is_paused() {
                            let deadline = *target_ns + i128::from(clock.pause_offset_ns().saturating_sub(*pause_offset))
                                + i128::from(pts.saturating_sub(frame.pts_90khz)) * 1_000_000_000 / 90_000;
                            let remaining = clock.remaining_until(u64::try_from(deadline.max(0)).unwrap_or(u64::MAX));
                            let wake = std::time::Instant::now() + remaining;
                            if !matches!(target.control_flow(), ControlFlow::WaitUntil(old) if old <= wake) {
                                target.set_control_flow(ControlFlow::WaitUntil(wake));
                            }
                        }
                    }
                    if ending && queued.is_empty() && !pending_unit {
                        send_feedback(&feedback, VideoFeedback::Drained);
                        target.exit();
                    }
                }
                _ => {}
            }
            let elapsed = display_window_start.elapsed();
            if elapsed >= Duration::from_secs(5) {
                crate::diagnostic_log!(
                    "video display window presented={} dropped={} elapsed_ms={} fps={:.3}",
                    display_window_presented,
                    display_window_dropped,
                    elapsed.as_millis(),
                    f64::from(display_window_presented) / elapsed.as_secs_f64()
                );
                headroom.log();
                headroom.clear();
                display_window_start = std::time::Instant::now();
                display_window_presented = 0;
                display_window_dropped = 0;
            }
            let _ = &window;
        })
        .map_err(|error| VideoSinkError::Backend(error.to_string()))
}

fn log_video_outcomes(presented_frames: u64, dropped_frames: u64) {
    let total = presented_frames.saturating_add(dropped_frames);
    if total != 0 && total.is_multiple_of(300) {
        crate::diagnostic_log!(
            "video outcomes total={total} presented={presented_frames} dropped={dropped_frames}"
        );
    }
}

struct ScheduledFrame {
    overlay: Vec<u8>,
    captions: Option<CaptionScreens>,
    frame: VideoFrame,
    pixels: Vec<u8>,
    deadline_ns: Option<u64>,
    drop_after_ns: u64,
    target_ns: i128,
    ready_headroom_us: Option<i64>,
    audio_queue_frames: Option<u32>,
    pause_offset_ns: u64,
    clock: Arc<dyn VideoTiming>,
}

impl ScheduledFrame {
    fn retime(
        &mut self,
        observation: dvd_p4_player_core::PresentationClock,
    ) -> Result<(), dvd_p4_player_core::PresentationError> {
        use dvd_p4_player_core::{PresentationPolicy, VideoDecision};
        let decision = PresentationPolicy::default().decide(
            self.frame.epoch,
            self.frame.pts_90khz,
            observation,
        )?;
        (self.deadline_ns, self.drop_after_ns) = match decision {
            VideoDecision::DropLate { .. } => (None, 0),
            VideoDecision::Present { drop_after_ns } => (None, drop_after_ns),
            VideoDecision::WaitUntil {
                deadline_ns,
                drop_after_ns,
            } => (Some(deadline_ns), drop_after_ns),
        };
        self.target_ns = i128::from(observation.monotonic_ns)
            + (i128::from(self.frame.pts_90khz) - i128::from(observation.pts_90khz))
                * 1_000_000_000
                / 90_000;
        self.pause_offset_ns = self.clock.pause_offset_ns();
        Ok(())
    }
}

/// Signed time to the picture PTS. Negative values mean that PTS passed.
pub(crate) fn signed_headroom_us(target_ns: i128, now_ns: u64) -> i64 {
    i64::try_from(
        ((target_ns - i128::from(now_ns)) / 1_000)
            .clamp(i128::from(i64::MIN), i128::from(i64::MAX)),
    )
    .expect("clamped deadline fits in i64")
}

#[derive(Default)]
struct HeadroomSamples {
    values: Vec<i64>,
    worst_us: i64,
    worst_pts: u64,
    below_frame: u32,
    late: u32,
}

impl HeadroomSamples {
    fn record(&mut self, value_us: i64, pts: u64, frame_period_us: i64) {
        if self.values.is_empty() || value_us < self.worst_us {
            self.worst_us = value_us;
            self.worst_pts = pts;
        }
        self.values.push(value_us);
        self.below_frame += u32::from(value_us < frame_period_us);
        self.late += u32::from(value_us < 0);
    }

    fn summary(&mut self) -> (usize, i64, i64, i64, u32, u32, u64) {
        self.values.sort_unstable();
        let count = self.values.len();
        if count == 0 {
            return (0, 0, 0, 0, 0, 0, 0);
        }
        (
            count,
            self.values[0],
            self.values[(count - 1) / 100],
            self.values[count / 2],
            self.below_frame,
            self.late,
            self.worst_pts,
        )
    }

    fn clear(&mut self) {
        self.values.clear();
        self.worst_us = 0;
        self.worst_pts = 0;
        self.below_frame = 0;
        self.late = 0;
    }
}

struct HeadroomWindow {
    ready: HeadroomSamples,
    render_start: HeadroomSamples,
    render_done: HeadroomSamples,
    audio_queue_min: u32,
}

impl Default for HeadroomWindow {
    fn default() -> Self {
        Self {
            ready: HeadroomSamples::default(),
            render_start: HeadroomSamples::default(),
            render_done: HeadroomSamples::default(),
            audio_queue_min: u32::MAX,
        }
    }
}

impl HeadroomWindow {
    fn log(&mut self) {
        let (ready_n, ready_min, ready_p01, ready_p50, ready_lt_frame, ready_late, ready_pts) =
            self.ready.summary();
        let (start_n, start_min, start_p01, _, _, start_late, _) = self.render_start.summary();
        let (done_n, done_min, done_p01, _, _, done_late, done_pts) = self.render_done.summary();
        crate::diagnostic_log!(
            "video headroom ready_n={ready_n} ready_min_us={ready_min} \
             ready_p01_us={ready_p01} ready_p50_us={ready_p50} \
             ready_lt_frame={ready_lt_frame} ready_late={ready_late} \
             ready_worst_pts={ready_pts} start_n={start_n} start_min_us={start_min} \
             start_p01_us={start_p01} start_late={start_late} \
             done_n={done_n} done_min_us={done_min} done_p01_us={done_p01} \
             done_late={done_late} done_worst_pts={done_pts} \
             audio_queue_min_frames={}",
            if self.audio_queue_min == u32::MAX {
                0
            } else {
                self.audio_queue_min
            },
        );
    }

    fn clear(&mut self) {
        self.ready.clear();
        self.render_start.clear();
        self.render_done.clear();
        self.audio_queue_min = u32::MAX;
    }
}

fn send_feedback(sender: &mpsc::SyncSender<VideoFeedback>, feedback: VideoFeedback) {
    let _ = sender.send(feedback);
}

fn validate_config(config: VideoConfig) -> Result<(), VideoSinkError> {
    if config.is_supported()
        && config.pixel_format == PixelFormat::Yuv420Planar
        && config.range == VideoRange::Limited
    {
        Ok(())
    } else {
        Err(VideoSinkError::InvalidConfiguration)
    }
}

struct PlaneTexture {
    texture: Texture2d,
    rgba_upload: Option<Vec<u8>>,
}

/// Allocates a mutable plane texture with an initial upload.
///
/// The texture is created through the immediate-data path rather than
/// `empty_with_format`: at least one GLES 3.2 driver accepts
/// `TexSubImage2D` only into an R8 texture created that way and silently
/// drops writes into an immutable one, leaving every plane at zero.
fn plane_texture(
    display: &WindowDisplay,
    width: u32,
    height: u32,
) -> Result<PlaneTexture, VideoSinkError> {
    let zero = vec![0_u8; width as usize * height as usize];
    let single_channel = Texture2d::with_format(
        display,
        RawImage2d {
            data: Cow::Owned(zero),
            width,
            height,
            format: ClientFormat::U8,
        },
        UncompressedFloatFormat::U8,
        MipmapsOption::NoMipmap,
    );
    match single_channel {
        Ok(texture) => Ok(PlaneTexture {
            texture,
            rgba_upload: None,
        }),
        Err(glium::texture::TextureCreationError::FormatNotSupported) => {
            // GLES 2.0 can lack R8. The shaders read only the red channel.
            // Keep one upload buffer per plane and reuse it for each frame.
            let rgba_upload = vec![0_u8; width as usize * height as usize * 4];
            let texture = Texture2d::with_mipmaps(
                display,
                RawImage2d {
                    data: Cow::Borrowed(&rgba_upload),
                    width,
                    height,
                    format: ClientFormat::U8U8U8U8,
                },
                MipmapsOption::NoMipmap,
            )
            .map_err(backend)?;
            Ok(PlaneTexture {
                texture,
                rgba_upload: Some(rgba_upload),
            })
        }
        Err(error) => Err(backend(error)),
    }
}

fn write_plane(plane: &mut PlaneTexture, bytes: &[u8], width: u32, height: u32) {
    write_plane_rows(plane, bytes, width, height, 0);
}

fn write_plane_rows(plane: &mut PlaneTexture, bytes: &[u8], width: u32, height: u32, bottom: u32) {
    let (bytes, format) = if let Some(rgba) = plane.rgba_upload.as_mut() {
        for (pixel, value) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(bytes) {
            pixel[0] = *value;
        }
        (&rgba[..bytes.len() * 4], ClientFormat::U8U8U8U8)
    } else {
        (bytes, ClientFormat::U8)
    };
    plane.texture.write(
        glium::Rect {
            left: 0,
            bottom,
            width,
            height,
        },
        RawImage2d {
            data: Cow::Borrowed(bytes),
            width,
            height,
            format,
        },
    );
}

fn rgba_texture(
    display: &WindowDisplay,
    config: VideoConfig,
    pixels: &[u8],
) -> Result<Texture2d, VideoSinkError> {
    if pixels.len() != usize::from(config.width) * usize::from(config.height) * 4 {
        return Err(VideoSinkError::InvalidConfiguration);
    }
    Texture2d::with_mipmaps(
        display,
        RawImage2d {
            data: Cow::Borrowed(pixels),
            width: u32::from(config.width),
            height: u32::from(config.height),
            format: ClientFormat::U8U8U8U8,
        },
        MipmapsOption::NoMipmap,
    )
    .map_err(backend)
}

struct PlaneSampler<'a> {
    texture: &'a Texture2d,
    behavior: Option<SamplerBehavior>,
}

impl AsUniformValue for PlaneSampler<'_> {
    fn as_uniform_value(&self) -> UniformValue<'_> {
        UniformValue::Texture2d(self.texture, self.behavior)
    }
}

fn plane_sampler(texture: &Texture2d, sampler_objects: bool) -> PlaneSampler<'_> {
    PlaneSampler {
        texture,
        behavior: sampler_objects.then_some(SamplerBehavior {
            wrap_function: (
                SamplerWrapFunction::Clamp,
                SamplerWrapFunction::Clamp,
                SamplerWrapFunction::Clamp,
            ),
            minify_filter: MinifySamplerFilter::Linear,
            magnify_filter: MagnifySamplerFilter::Linear,
            ..SamplerBehavior::default()
        }),
    }
}

struct PlaneRanges {
    y: std::ops::Range<usize>,
    cb: std::ops::Range<usize>,
    cr: std::ops::Range<usize>,
}

fn plane_ranges(config: VideoConfig, actual: usize) -> Result<PlaneRanges, VideoSinkError> {
    let luma = usize::from(config.width)
        .checked_mul(usize::from(config.height))
        .ok_or(VideoSinkError::InvalidConfiguration)?;
    let chroma = luma / 4;
    let expected = luma
        .checked_add(chroma.saturating_mul(2))
        .ok_or(VideoSinkError::InvalidConfiguration)?;
    if actual != expected {
        return Err(VideoSinkError::InvalidFrameLength {
            expected: u32::try_from(expected).unwrap_or(u32::MAX),
            actual,
        });
    }
    Ok(PlaneRanges {
        y: 0..luma,
        cb: luma..luma + chroma,
        cr: luma + chroma..expected,
    })
}

#[cfg(test)]
#[allow(clippy::cast_possible_truncation)] // Scale is bounded to 0..=1.
fn aspect_scale(
    config: VideoConfig,
    framebuffer: (u32, u32),
    output_pixel_aspect: (u32, u32),
) -> [f32; 2] {
    dvd_p4_player_core::geometry::Viewport::fit_with_pixel_aspect(
        (config.width, config.height),
        (config.display_aspect_num, config.display_aspect_den),
        framebuffer,
        output_pixel_aspect,
    )
    .map_or([0.0, 0.0], |v| {
        [
            (v.width / f64::from(framebuffer.0)) as f32,
            (v.height / f64::from(framebuffer.1)) as f32,
        ]
    })
}

fn probe_config() -> VideoConfig {
    VideoConfig {
        epoch: 1,
        width: 720,
        height: 480,
        pixel_format: PixelFormat::Yuv420Planar,
        range: VideoRange::Limited,
        matrix: ColourMatrix::Bt601,
        frame_rate_num: 30_000,
        frame_rate_den: 1_001,
        display_aspect_num: 4,
        display_aspect_den: 3,
    }
}

fn probe_frame(config: VideoConfig) -> Result<Vec<u8>, VideoSinkError> {
    let bytes = usize::try_from(
        config
            .frame_bytes()
            .map_err(|_| VideoSinkError::InvalidConfiguration)?,
    )
    .map_err(|_| VideoSinkError::InvalidConfiguration)?;
    let ranges = plane_ranges(config, bytes)?;
    let mut frame = vec![0_u8; bytes];
    let width = usize::from(config.width);
    for (index, value) in frame[ranges.y].iter_mut().enumerate() {
        let column = index % width;
        *value = match column * 8 / width {
            0 => 180,
            1 => 168,
            2 => 145,
            3 => 133,
            4 => 63,
            5 => 51,
            6 => 28,
            _ => 16,
        };
    }
    frame[ranges.cb].fill(128);
    frame[ranges.cr].fill(128);
    Ok(frame)
}

fn backend(error: impl fmt::Display) -> VideoSinkError {
    VideoSinkError::Backend(error.to_string())
}

fn apply_proxy_captions(
    renderer: &mut GliumVideoSink,
    captions: Option<&CaptionScreens>,
    overlay: &[u8],
    channel: CaptionChannel,
    pts: u64,
    subtitles_enabled: bool,
    forced: bool,
) -> Result<(), VideoSinkError> {
    let size = (renderer.config.width, renderer.config.height);
    let mut canvas = proxy_overlay_canvas(overlay, size, subtitles_enabled, forced)?;
    if let Some(screen) = captions.and_then(|screens| {
        channel
            .screen_index()
            .and_then(|channel| screens.get(channel))
    }) {
        paint_captions(&mut canvas, size, screen, (pts / 45_000).is_multiple_of(2))?;
    }
    renderer.set_dvd_overlay(&canvas)
}

fn proxy_overlay_canvas(
    overlay: &[u8],
    size: (u16, u16),
    subtitles_enabled: bool,
    forced: bool,
) -> Result<Vec<u8>, VideoSinkError> {
    let length = usize::from(size.0) * usize::from(size.1) * 4;
    if !overlay.is_empty() && overlay.len() != length {
        return Err(VideoSinkError::InvalidConfiguration);
    }
    let canvas = if overlay.is_empty() || (!subtitles_enabled && !forced) {
        vec![0; length]
    } else {
        overlay.to_vec()
    };
    Ok(canvas)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_number_entry_submits_multiple_digits_and_clears_other_input() {
        use glium::winit::keyboard::{Key, NamedKey};
        let mut entry = MenuNumberEntry::default();
        let mut input = |key| proxy_key_input(&key, CaptionChannel::OFF, true, &mut entry);
        assert_eq!(input(Key::Character("4".into())), None);
        assert_eq!(input(Key::Character("6".into())), None);
        assert_eq!(
            input(Key::Named(NamedKey::Enter)),
            Some(ProxyControl::Nav(NavAction::Numeric(46)))
        );
        assert_eq!(
            input(Key::Named(NamedKey::Enter)),
            Some(ProxyControl::Nav(NavAction::Activate))
        );
        assert_eq!(input(Key::Character("0".into())), None);
        assert_eq!(input(Key::Named(NamedKey::Enter)), None);
        for _ in 0..10 {
            assert_eq!(input(Key::Character("9".into())), None);
        }
        assert_eq!(input(Key::Named(NamedKey::Enter)), None);
        assert_eq!(input(Key::Character("5".into())), None);
        assert_eq!(
            input(Key::Named(NamedKey::ArrowRight)),
            Some(ProxyControl::Nav(NavAction::Right))
        );
        assert_eq!(
            input(Key::Named(NamedKey::Enter)),
            Some(ProxyControl::Nav(NavAction::Activate))
        );
    }

    #[test]
    fn proxy_window_keys_match_local_playback_controls() {
        use glium::winit::keyboard::{Key, NamedKey};

        let input = |key| {
            proxy_key_input(
                &key,
                CaptionChannel::OFF,
                true,
                &mut MenuNumberEntry::default(),
            )
        };
        assert_eq!(
            input(Key::Named(NamedKey::Space)),
            Some(ProxyControl::TogglePause)
        );
        assert_eq!(
            input(Key::Named(NamedKey::ArrowRight)),
            Some(ProxyControl::Nav(NavAction::Right))
        );
        assert_eq!(
            input(Key::Character("j".into())),
            Some(ProxyControl::SeekBySeconds(-10))
        );
        assert_eq!(
            input(Key::Character("J".into())),
            Some(ProxyControl::SeekBySeconds(-60))
        );
        assert_eq!(
            input(Key::Character("a".into())),
            Some(ProxyControl::NextAudio)
        );
        assert_eq!(
            input(Key::Character("s".into())),
            Some(ProxyControl::NextSubtitle)
        );
        assert_eq!(
            input(Key::Named(NamedKey::Enter)),
            Some(ProxyControl::Nav(NavAction::Activate))
        );
    }

    #[test]
    fn proxy_pointer_uses_dvd_coordinates_and_excludes_bars() {
        let config = VideoConfig {
            epoch: 1,
            width: 720,
            height: 480,
            pixel_format: PixelFormat::Yuv420Planar,
            range: VideoRange::Limited,
            matrix: ColourMatrix::Bt601,
            frame_rate_num: 25,
            frame_rate_den: 1,
            display_aspect_num: 16,
            display_aspect_den: 9,
        };
        assert_eq!(
            proxy_pointer_input((400.0, 300.0), config, (800, 600), (1, 1), false, true),
            Some(ProxyControl::Nav(NavAction::Point {
                x: 360,
                y: 240,
                activate: true
            }))
        );
        assert_eq!(
            proxy_pointer_input((400.0, 50.0), config, (800, 600), (1, 1), false, false),
            None
        );
    }

    #[test]
    fn normal_overlay_can_be_hidden_but_forced_overlay_remains() {
        let pixels = [255, 0, 0, 255, 0, 255, 0, 128];
        assert_eq!(
            proxy_overlay_canvas(&pixels, (2, 1), true, false).unwrap(),
            pixels
        );
        assert_eq!(
            proxy_overlay_canvas(&pixels, (2, 1), false, false).unwrap(),
            [0; 8]
        );
        assert_eq!(
            proxy_overlay_canvas(&pixels, (2, 1), false, true).unwrap(),
            pixels
        );
        assert_eq!(
            proxy_overlay_canvas(&[], (2, 1), true, false).unwrap(),
            [0; 8]
        );
        assert!(proxy_overlay_canvas(&pixels[..7], (2, 1), true, false).is_err());
    }

    #[test]
    fn canonical_frame_splits_into_exact_visible_planes() {
        let config = probe_config();
        let ranges = plane_ranges(config, 518_400).unwrap();
        assert_eq!(ranges.y, 0..345_600);
        assert_eq!(ranges.cb, 345_600..432_000);
        assert_eq!(ranges.cr, 432_000..518_400);
    }

    #[test]
    fn display_aspect_preserves_letterbox_and_pillarbox() {
        let config = probe_config();
        assert_scale(aspect_scale(config, (800, 600), (1, 1)), [1.0, 1.0]);
        assert_scale(aspect_scale(config, (1_600, 900), (1, 1)), [0.75, 1.0]);
        assert_scale(aspect_scale(config, (600, 800), (1, 1)), [1.0, 0.5625]);
    }

    #[test]
    fn composite_rendering_and_pointer_mapping_agree() {
        let mut config = probe_config();
        assert_scale(aspect_scale(config, (720, 480), (8, 9)), [1.0, 1.0]);
        config.display_aspect_num = 16;
        config.display_aspect_den = 9;
        assert_scale(aspect_scale(config, (720, 480), (8, 9)), [1.0, 0.75]);
        assert_eq!(
            proxy_pointer_input((360.0, 60.0), config, (720, 480), (8, 9), true, true),
            Some(ProxyControl::Nav(NavAction::Point {
                x: 360,
                y: 0,
                activate: true
            })),
        );
        assert_eq!(
            proxy_pointer_input((360.0, 59.0), config, (720, 480), (8, 9), true, true),
            None,
        );
    }

    #[test]
    fn test_pattern_has_canonical_size_and_neutral_chroma() {
        let config = probe_config();
        let frame = probe_frame(config).unwrap();
        assert_eq!(frame.len(), 518_400);
        assert!(frame[345_600..].iter().all(|sample| *sample == 128));
    }

    fn assert_scale(actual: [f32; 2], expected: [f32; 2]) {
        assert!((actual[0] - expected[0]).abs() < f32::EPSILON);
        assert!((actual[1] - expected[1]).abs() < f32::EPSILON);
    }
}
