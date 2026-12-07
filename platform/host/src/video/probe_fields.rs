//! Generated field patterns and literal RGB expectations. No media is required.

use super::{GliumVideoSink, VideoSinkError, output::ScanMode};
use dvd_p4_mpeg2::{FieldParity, PresentationCadence};
use dvd_p4_player_core::presentation::VideoFrame;

pub(super) fn verify(sink: &mut GliumVideoSink, frame: VideoFrame) -> Result<(), VideoSinkError> {
    let output = sink.output_info.clone();
    let aspect = sink.output_pixel_aspect;
    let config = sink.config;
    sink.probe_dimensions = Some((720, 480));
    let result = checks(sink, frame);
    sink.config = config;
    sink.output_info = output;
    sink.output_pixel_aspect = aspect;
    sink.probe_dimensions = None;
    sink.flush_cadence();
    result
}

fn check_warm_up(
    sink: &mut GliumVideoSink,
    frame: VideoFrame,
    fields: PresentationCadence,
) -> Result<(), VideoSinkError> {
    sink.warm_up(frame, fields)?;
    if sink.cadence.is_some() {
        return Err(super::backend("warm-up retained a media cadence"));
    }
    check(sink, [[0, 0, 0]; 2], "startup warm-up stays black")
}

fn check_transition(
    sink: &mut GliumVideoSink,
    mut frame: VideoFrame,
    fields: PresentationCadence,
) -> Result<(), VideoSinkError> {
    let menu = pattern(sink.config, [235, 235], [128, 128]);
    sink.flush_cadence();
    sink.present_cadenced(frame, &menu, fields)?;
    sink.hold_picture()?;
    let held: Vec<Vec<(u8, u8, u8, u8)>> = sink.held_image.as_ref().unwrap().read();
    sink.flush_cadence();
    let mut config = sink.config;
    config.epoch += 1;
    sink.reconfigure(config)?;
    frame.epoch = config.epoch;
    let title = pattern(config, [16, 16], [128, 128]);
    sink.preroll(frame, &title, fields, false)?;
    sink.redraw()?;
    let retained: Vec<Vec<(u8, u8, u8, u8)>> = sink.held_image.as_ref().unwrap().read();
    if held != retained || sink.cadence.is_some() {
        return Err(super::backend(
            "preroll changed the held menu or started cadence",
        ));
    }
    check(
        sink,
        [[0, 0, 0], [255, 255, 255]],
        "preroll first field only",
    )?;
    sink.present_cadenced(frame, &title, fields)?;
    if sink.held_image.is_some() {
        return Err(super::backend("title did not release the held menu"));
    }
    check(
        sink,
        [[0, 0, 0], [255, 255, 255]],
        "title retains last menu field",
    )?;
    sink.advance_field(frame.pts_90khz + u64::from(frame.duration_90khz) / 2)?;
    check(sink, [[0, 0, 0]; 2], "title second field")?;
    sink.flush_cadence();
    sink.preroll(frame, &menu, fields, true)?;
    sink.present_cadenced(frame, &menu, fields)?;
    check(sink, [[255, 255, 255]; 2], "paused preview has both fields")
}

fn check_preparation(
    sink: &mut GliumVideoSink,
    mut frame: VideoFrame,
) -> Result<(), VideoSinkError> {
    let fields = PresentationCadence::InterlacedFields {
        first: FieldParity::Top,
        count: 2,
        progressive_frame: false,
    };
    let sample = |plane: &super::PlaneTexture| {
        let pixels: Vec<Vec<(u8, u8, u8, u8)>> = plane.texture.read();
        pixels[0][0].0
    };
    for scan in [ScanMode::Progressive, ScanMode::Interlaced] {
        sink.output_info.scan = scan;
        sink.output_info.native_fullscreen = true;
        sink.flush_cadence();
        let old = pattern(sink.config, [16, 16], [128, 128]);
        sink.present_cadenced(frame, &old, fields)?;
        frame.pts_90khz += u64::from(frame.duration_90khz);
        let mut next = pattern(sink.config, [235, 235], [80, 80]);
        let chroma_end = usize::from(sink.config.width) * usize::from(sink.config.height) * 5 / 4;
        next[chroma_end..].fill(170);
        sink.prepare_frame_step(sink.config, frame, &next)?;
        if sink.preparation.phase(frame) != 1 || sink.preparation.ready(frame) {
            return Err(super::backend("partial preparation was marked complete"));
        }
        if [sample(&sink.y), sample(&sink.cb), sample(&sink.cr)] != [16, 128, 128] {
            return Err(super::backend("partial preparation changed active planes"));
        }
        sink.prepare_frame(sink.config, frame, &next)?;
        let active = [sample(&sink.y), sample(&sink.cb), sample(&sink.cr)];
        let slot = sink.preparation.slot(frame);
        let spare = sink.prepared_planes[slot]
            .as_ref()
            .unwrap()
            .each_ref()
            .map(sample);
        if active != [16, 128, 128] || spare != [235, 80, 170] {
            return Err(super::backend(
                "preparation changed active planes or omitted chroma",
            ));
        }
        let later = VideoFrame {
            pts_90khz: frame.pts_90khz + u64::from(frame.duration_90khz),
            ..frame
        };
        sink.prepare_frame(sink.config, later, &old)?;
        if !sink.preparation.ready(frame) || !sink.preparation.ready(later) {
            return Err(super::backend("two future pictures did not remain ready"));
        }
        sink.present_cadenced(frame, &next, fields)?;
        if [sample(&sink.y), sample(&sink.cb), sample(&sink.cr)] != [235, 80, 170] {
            return Err(super::backend(
                "presentation did not activate prepared planes",
            ));
        }
        if !sink.preparation.ready(later) {
            return Err(super::backend(
                "front presentation discarded the next prepared picture",
            ));
        }
        // Invalidate the second slot and exercise partial foreground completion.
        sink.retain_prepared(&[]);
        frame.pts_90khz += u64::from(frame.duration_90khz);
        sink.prepare_frame_step(sink.config, frame, &old)?;
        // A due picture must finish a partial preparation before activating it.
        sink.present_cadenced(frame, &old, fields)?;
        if [sample(&sink.y), sample(&sink.cb), sample(&sink.cr)] != [16, 128, 128] {
            return Err(super::backend("partial presentation mixed picture planes"));
        }
        frame.pts_90khz += u64::from(frame.duration_90khz);
        sink.prepare_frame_step(sink.config, frame, &next)?;
        sink.flush_cadence();
        if sink.preparation.phase(frame) != 0 || sink.preparation.has_ready() {
            return Err(super::backend("flush retained a prepared picture"));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_lines)] // Keep the GPU cadence checks in presentation order.
fn checks(sink: &mut GliumVideoSink, mut frame: VideoFrame) -> Result<(), VideoSinkError> {
    sink.output_pixel_aspect = (1, 1);
    let fields = PresentationCadence::InterlacedFields {
        first: FieldParity::Top,
        count: 2,
        progressive_frame: false,
    };
    check_preparation(sink, frame)?;
    let pixels = pattern(sink.config, [16, 235], [128, 128]);
    sink.output_info.scan = ScanMode::Progressive;
    sink.output_info.native_fullscreen = true;
    sink.flush_cadence();
    check_warm_up(sink, frame, fields)?;
    sink.present_cadenced(frame, &pixels, fields)?;
    check(sink, [[0, 0, 0]; 2], "bob top")?;
    sink.advance(frame.pts_90khz + u64::from(frame.duration_90khz) / 2)?;
    check(sink, [[255, 255, 255]; 2], "bob bottom")?;

    sink.flush_cadence();
    sink.present_cadenced(
        frame,
        &pixels,
        PresentationCadence::InterlacedFields {
            first: FieldParity::Top,
            count: 3,
            progressive_frame: true,
        },
    )?;
    check(
        sink,
        [[0, 0, 0], [255, 255, 255]],
        "progressive picture without bob",
    )?;
    sink.advance(frame.pts_90khz + u64::from(frame.duration_90khz) * 2 / 3)?;
    check(
        sink,
        [[0, 0, 0], [255, 255, 255]],
        "repeated progressive field",
    )?;

    let mut chroma_ramp = pattern(sink.config, [128, 128], [128, 128]);
    let luma = usize::from(sink.config.width) * usize::from(sink.config.height);
    for (row, line) in chroma_ramp[luma..luma + luma / 4]
        .chunks_mut(usize::from(sink.config.width) / 2)
        .enumerate()
    {
        line.fill(if (row / 2) % 2 == 0 { 16 } else { 235 });
    }
    sink.flush_cadence();
    sink.present_cadenced(frame, &chroma_ramp, fields)?;
    check_pixel(sink, 2, [131, 142, 71], "top chroma position")?;
    sink.advance(frame.pts_90khz + u64::from(frame.duration_90khz) / 2)?;
    check_pixel(sink, 3, [131, 164, 0], "bottom chroma position")?;

    sink.output_info.scan = ScanMode::Interlaced;
    sink.flush_cadence();
    // Configuration can allocate the target before any picture arrives.
    // The first picture must still populate both field rows.
    sink.ensure_raster()?;
    sink.present_cadenced(frame, &pixels, fields)?;
    check(sink, [[0, 0, 0], [255, 255, 255]], "weave parity")?;
    let mut next = frame;
    next.pts_90khz += u64::from(frame.duration_90khz);
    let inverse = pattern(sink.config, [235, 16], [128, 128]);
    sink.prepare_frame(sink.config, next, &inverse)?;
    sink.advance_field(frame.pts_90khz + u64::from(frame.duration_90khz) / 2)?;
    check(
        sink,
        [[0, 0, 0], [255, 255, 255]],
        "prepared picture leaves active fields intact",
    )?;
    frame = next;
    sink.present_cadenced(frame, &inverse, fields)?;
    check(sink, [[255, 255, 255]; 2], "retain opposite field")?;
    sink.advance(frame.pts_90khz + u64::from(frame.duration_90khz) / 2)?;
    check(sink, [[255, 255, 255], [0, 0, 0]], "replace bottom field")?;
    frame.pts_90khz += u64::from(frame.duration_90khz);
    sink.present_cadenced(
        frame,
        &pixels,
        PresentationCadence::InterlacedFields {
            first: FieldParity::Bottom,
            count: 2,
            progressive_frame: false,
        },
    )?;
    check(sink, [[255, 255, 255]; 2], "bottom first keeps top")?;
    sink.advance(frame.pts_90khz + u64::from(frame.duration_90khz) / 2)?;
    check(
        sink,
        [[0, 0, 0], [255, 255, 255]],
        "bottom first replaces top",
    )?;

    check_transition(sink, frame, fields)?;
    frame.epoch = sink.config.epoch;
    let colour = pattern(sink.config, [128, 128], [16, 235]);
    sink.flush_cadence();
    sink.present_cadenced(frame, &colour, fields)?;
    check(sink, [[131, 175, 0], [131, 89, 255]], "chroma parity")?;
    sink.config.display_aspect_num = 16;
    sink.config.display_aspect_den = 9;
    sink.output_pixel_aspect =
        super::window::composite_pixel_aspect(sink.raster_dimensions).unwrap_or((1, 1));
    sink.flush_cadence();
    sink.present_cadenced(frame, &pixels, fields)?;
    check(sink, [[0, 0, 0], [255, 255, 255]], "field letterbox scale")?;
    crate::diagnostic_log!(
        "video field probe passed: bob, row parity, retained opposite field, chroma, letterbox"
    );
    Ok(())
}

fn pattern(
    config: dvd_p4_player_core::presentation::VideoConfig,
    y_values: [u8; 2],
    cb_values: [u8; 2],
) -> Vec<u8> {
    let width = usize::from(config.width);
    let luma = width * usize::from(config.height);
    let mut bytes = vec![128; luma * 3 / 2];
    for (row, line) in bytes[..luma].chunks_mut(width).enumerate() {
        line.fill(y_values[row & 1]);
    }
    for (row, line) in bytes[luma..luma + luma / 4]
        .chunks_mut(width / 2)
        .enumerate()
    {
        line.fill(cb_values[row & 1]);
    }
    bytes
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // Viewport lies inside the raster.
fn check(sink: &GliumVideoSink, expected: [[u8; 3]; 2], label: &str) -> Result<(), VideoSinkError> {
    let raster = sink
        .raster
        .as_ref()
        .ok_or(VideoSinkError::InvalidConfiguration)?;
    let pixels: Vec<Vec<(u8, u8, u8, u8)>> = raster.read();
    let viewport = sink.viewport(sink.raster_dimensions);
    let width = sink.raster_dimensions.0 as usize;
    let height = sink.raster_dimensions.1 as usize;
    let start = (viewport[1] + viewport[3] * 0.25) as usize;
    let end = (viewport[1] + viewport[3] * 0.75) as usize;
    let column = (viewport[0] + viewport[2] * 0.5) as usize;
    if end <= start + 2 || column >= width || end >= height {
        return Err(VideoSinkError::InvalidConfiguration);
    }
    // Allow GLES interpolation, conversion, and target quantization error.
    // The field patterns differ by at least 80 code values.
    for row in start..end {
        let (red, green, blue, _) = pixels[height - 1 - row][column];
        let actual = [red, green, blue];
        if actual
            .into_iter()
            .zip(expected[row & 1])
            .any(|(a, e)| a.abs_diff(e) > 8)
        {
            let neighbors: Vec<_> = (0..6)
                .map(|offset| pixels[height - 1 - start - offset][column])
                .collect();
            return Err(VideoSinkError::Backend(format!(
                "field probe {label}: row={row} actual={actual:?} expected={:?} neighbors={neighbors:?} dimensions={:?} viewport={viewport:?} state={:?}",
                expected[row & 1],
                sink.raster_dimensions,
                sink.cadence
            )));
        }
    }
    Ok(())
}

// Literal values check H.262 Figure 6-2 sample offsets, separate from shader math.
fn check_pixel(
    sink: &GliumVideoSink,
    top_row: usize,
    expected: [u8; 3],
    label: &str,
) -> Result<(), VideoSinkError> {
    let pixels: Vec<Vec<(u8, u8, u8, u8)>> = sink
        .raster
        .as_ref()
        .ok_or(VideoSinkError::InvalidConfiguration)?
        .read();
    let height = sink.raster_dimensions.1 as usize;
    let (red, green, blue, _) = pixels[height - 1 - top_row][sink.raster_dimensions.0 as usize / 2];
    let actual = [red, green, blue];
    if actual
        .into_iter()
        .zip(expected)
        .any(|(a, e)| a.abs_diff(e) > 8)
    {
        return Err(VideoSinkError::Backend(format!(
            "field probe {label}: actual={actual:?} expected={expected:?}"
        )));
    }
    Ok(())
}
