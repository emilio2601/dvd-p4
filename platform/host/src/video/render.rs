//! Field-separated sampling derived from H.262 (02/2000), second edition,
//! clause 6.1.1.8, Figures 6-1 through 6-4. Filtering is project policy.

use super::{VideoSinkError, WindowDisplay, backend};
use dvd_p4_player_core::presentation::{ColourMatrix, VideoConfig};
use glium::{Program, program};

#[allow(clippy::cast_possible_truncation)] // Framebuffer coordinates fit in f32.
pub(super) fn viewport(
    config: VideoConfig,
    dimensions: (u32, u32),
    pixel_aspect: (u32, u32),
    fields: bool,
) -> [f32; 4] {
    let Some(v) = dvd_p4_player_core::geometry::Viewport::fit_with_pixel_aspect(
        (config.width, config.height),
        (config.display_aspect_num, config.display_aspect_den),
        dimensions,
        pixel_aspect,
    ) else {
        return [0.0; 4];
    };
    let v = if fields { v.field_aligned() } else { v };
    [v.x as f32, v.y as f32, v.width as f32, v.height as f32]
}

// ITU-T H.273 (07/2024), Table 4 and equations 45–47; limited-range chroma.
pub(super) const fn chroma_gain(matrix: ColourMatrix) -> [f32; 4] {
    let (kr, kb) = match matrix {
        ColourMatrix::Bt601 => (0.299, 0.114),
        ColourMatrix::Bt709 => (0.2126, 0.0722),
        ColourMatrix::Fcc => (0.30, 0.11),
        ColourMatrix::Smpte240M => (0.212, 0.087),
    };
    let kg = 1.0 - kr - kb;
    let red = 2.0 * (1.0 - kr) * (255.0 / 224.0);
    let blue = 2.0 * (1.0 - kb) * (255.0 / 224.0);
    [red, blue * kb / kg, red * kr / kg, blue]
}

const VERTEX: &str = r"
    VERTEX_IN vec2 position;
    VERTEX_IN vec2 tex_coord;
    VERTEX_OUT vec2 v_tex_coord;
    void main() { v_tex_coord = tex_coord; gl_Position = vec4(position, 0.0, 1.0); }
";

const YUV: &str = r"
    FRAGMENT_IN vec2 v_tex_coord;
    uniform sampler2D y_plane;
    uniform sampler2D cb_plane;
    uniform sampler2D cr_plane;
    uniform vec4 chroma_gain;
    uniform vec2 source_size;
    uniform vec2 output_size;
    uniform vec4 viewport;
    uniform float source_parity;
    uniform float destination_parity;
    uniform bool field_samples;

    // Interpolate two rows from the same field. Hardware vertical filtering
    // never receives a coordinate between rows of opposite parity.
    float field_sample(sampler2D plane, float x, float field_row, float height, float parity) {
        float last = floor((height - 1.0 - parity) / 2.0);
        float row = clamp(field_row, 0.0, last);
        float low = floor(row);
        float high = min(low + 1.0, last);
        float a = SAMPLE(plane, vec2(x, (2.0 * low + parity + 0.5) / height)).r;
        float b = SAMPLE(plane, vec2(x, (2.0 * high + parity + 0.5) / height)).r;
        return mix(a, b, row - low);
    }
    void main() {
        float output_row = floor(v_tex_coord.y * output_size.y);
        if (destination_parity >= 0.0 && mod(output_row, 2.0) != destination_parity) discard;
        vec2 point = v_tex_coord * output_size;
        vec2 uv = (point - viewport.xy) / viewport.zw;
        if (uv.x < 0.0 || uv.x >= 1.0 || uv.y < 0.0 || uv.y >= 1.0) {
            RESULT = vec4(0.0, 0.0, 0.0, 1.0); return;
        }
        float row = uv.y * source_size.y - 0.5;
        if (destination_parity >= 0.0 && field_samples) {
            float field_row = (output_row - viewport.y - destination_parity) / 2.0;
            row = 2.0 * ((field_row + 0.5) * source_size.y / viewport.w - 0.5) + source_parity;
        }
        float x = clamp(uv.x, 0.5 / source_size.x, 1.0 - 0.5 / source_size.x);
        // MPEG-2 4:2:0 chroma is horizontally co-sited with alternate luma.
        float cx = clamp(uv.x + 0.5 / source_size.x, 1.0 / source_size.x, 1.0 - 1.0 / source_size.x);
        float y; float cb; float cr;
        if (field_samples) {
            y = field_sample(y_plane, x, (row - source_parity) / 2.0, source_size.y, source_parity);
            // Interlaced chroma centers: top at 4k+0.5, bottom at 4k+2.5.
            float cfield = (row - 0.5 - 2.0 * source_parity) / 4.0;
            cb = field_sample(cb_plane, cx, cfield, source_size.y / 2.0, source_parity);
            cr = field_sample(cr_plane, cx, cfield, source_size.y / 2.0, source_parity);
        } else {
            y = SAMPLE(y_plane, vec2(x, clamp(uv.y, 0.5 / source_size.y, 1.0 - 0.5 / source_size.y))).r;
            float cy = clamp(uv.y, 1.0 / source_size.y, 1.0 - 1.0 / source_size.y);
            cb = SAMPLE(cb_plane, vec2(cx, cy)).r;
            cr = SAMPLE(cr_plane, vec2(cx, cy)).r;
        }
        y = 1.164383 * (y - 0.062745); cb -= 128.0 / 255.0; cr -= 128.0 / 255.0;
        RESULT = vec4(clamp(vec3(y + chroma_gain.x * cr, y - chroma_gain.y * cb - chroma_gain.z * cr, y + chroma_gain.w * cb), 0.0, 1.0), 1.0);
    }
";

const BLIT: &str = r"
    FRAGMENT_IN vec2 v_tex_coord;
    uniform sampler2D raster;
    uniform sampler2D dvd_overlay;
    uniform bool composite_overlay;
    uniform vec2 output_size;
    uniform vec2 source_size;
    uniform vec4 viewport;
    void main() {
        vec3 rgb = SAMPLE(raster, vec2(v_tex_coord.x, 1.0 - v_tex_coord.y)).rgb;
        vec2 uv = (v_tex_coord * output_size - viewport.xy) / viewport.zw;
        if (composite_overlay && uv.x >= 0.0 && uv.x < 1.0 && uv.y >= 0.0 && uv.y < 1.0) {
            uv = clamp(uv, 0.5 / source_size, vec2(1.0) - 0.5 / source_size);
            vec4 overlay = SAMPLE(dvd_overlay, uv);
            rgb = mix(rgb, overlay.rgb, overlay.a);
        }
        RESULT = vec4(rgb, 1.0);
    }
";

pub(super) fn programs(display: &WindowDisplay) -> Result<(Program, Program), VideoSinkError> {
    Ok((program(display, YUV)?, program(display, BLIT)?))
}

fn program(display: &WindowDisplay, fragment: &str) -> Result<Program, VideoSinkError> {
    let vertex_140 =
        format!("#version 140\n#define VERTEX_IN in\n#define VERTEX_OUT out\n{VERTEX}");
    let vertex_es =
        format!("#version 100\n#define VERTEX_IN attribute\n#define VERTEX_OUT varying\n{VERTEX}");
    let fragment_140 = format!(
        "#version 140\n#define FRAGMENT_IN in\n#define SAMPLE texture\n#define RESULT color\nout vec4 color;\n{fragment}"
    );
    let fragment_es = format!(
        "#version 100\n#ifdef GL_FRAGMENT_PRECISION_HIGH\nprecision highp float;\n#else\nprecision mediump float;\n#endif\n#define FRAGMENT_IN varying\n#define SAMPLE texture2D\n#define RESULT gl_FragColor\n{fragment}"
    );
    program!(display,
        140 => { vertex: &vertex_140, fragment: &fragment_140 },
        100 es => { vertex: &vertex_es, fragment: &fragment_es },
    )
    .map_err(backend)
}

#[cfg(test)]
#[allow(clippy::float_cmp)] // Exact integer row boundaries are the contract.
mod tests {
    use super::*;
    #[test]
    fn limited_range_chroma_uses_the_signalled_matrix() {
        // Y=128, Cb=240, Cr=64. Compare before display clipping.
        let y = 112.0 / 219.0;
        let cb = 112.0 / 255.0;
        let cr = -64.0 / 255.0;
        for (matrix, expected) in [
            (ColourMatrix::Fcc, [0.111_416, 0.548_873, 1.401_416]),
            (ColourMatrix::Bt601, [0.110_844, 0.543_386, 1.397_416]),
            (ColourMatrix::Bt709, [0.061_473, 0.551_503, 1.439_216]),
            (ColourMatrix::Smpte240M, [0.061_130, 0.534_282, 1.424_416]),
        ] {
            let [r, gb, gr, b] = chroma_gain(matrix);
            let rgb = [y + r * cr, y - gb * cb - gr * cr, y + b * cb];
            for (value, reference) in rgb.into_iter().zip(expected) {
                assert!((value - reference).abs() < 0.00001);
            }
        }
    }

    #[test]
    fn interlaced_letterbox_uses_even_row_boundaries() {
        let mut config = super::super::probe_config();
        config.display_aspect_num = 16;
        config.display_aspect_den = 9;
        assert_eq!(
            viewport(config, (720, 480), (8, 9), true),
            [0.0, 60.0, 720.0, 360.0]
        );
        let v = viewport(config, (720, 482), (8, 9), true);
        assert_eq!(v[1] % 2.0, 0.0);
        assert_eq!(v[3] % 2.0, 0.0);
    }
}
