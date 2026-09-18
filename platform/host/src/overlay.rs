//! Small project-authored bitmap text for host playback notices.
use crate::video::VideoSinkError;
use glium::{
    Program, Surface, VertexBuffer, implement_vertex,
    index::{NoIndices, PrimitiveType},
    program, uniform,
};

#[derive(Clone, Copy)]
struct Vertex {
    position: [f32; 2],
    shade: f32,
}
implement_vertex!(Vertex, position, shade);
pub(crate) struct Overlay {
    vertices: VertexBuffer<Vertex>,
    program: Program,
}
impl Overlay {
    pub(crate) fn new(
        display: &glium::Display<glium::glutin::surface::WindowSurface>,
        text: &str,
    ) -> Result<Self, VideoSinkError> {
        let mut vertices = Vec::new();
        let bytes: Vec<_> = text.bytes().take(64).collect();
        let mut rect = |x: f32, y: f32, w: f32, h: f32, shade| {
            for position in [
                [x, y],
                [x + w, y],
                [x, y + h],
                [x, y + h],
                [x + w, y],
                [x + w, y + h],
            ] {
                vertices.push(Vertex { position, shade });
            }
        };
        rect(
            10.0,
            10.0,
            f32::from(u16::try_from(bytes.len()).unwrap()) * 12.0 + 12.0,
            26.0,
            0.05,
        );
        for (column, byte) in bytes.into_iter().enumerate() {
            for (row, bits) in glyph(byte).into_iter().enumerate() {
                for bit in 0..5_u8 {
                    if bits & (1 << (4 - bit)) != 0 {
                        rect(
                            16.0 + f32::from(u16::try_from(column).unwrap()) * 12.0
                                + f32::from(bit) * 2.0,
                            16.0 + f32::from(u16::try_from(row).unwrap()) * 2.0,
                            2.0,
                            2.0,
                            1.0,
                        );
                    }
                }
            }
        }
        let program = glium::program!(display,
            140 => {
                vertex: "#version 140\nin vec2 position; in float shade; out float value; uniform vec2 viewport; void main(){ value=shade; gl_Position=vec4(position/viewport*vec2(2,-2)+vec2(-1,1),0,1); }",
                fragment: "#version 140\nin float value; out vec4 color; void main(){ color=vec4(value,value,value,1); }"
            },
            100 es => {
                vertex: "#version 100\nattribute vec2 position; attribute float shade; varying float value; uniform vec2 viewport; void main(){ value=shade; gl_Position=vec4(position/viewport*vec2(2,-2)+vec2(-1,1),0,1); }",
                fragment: "#version 100\nprecision mediump float; varying float value; void main(){ gl_FragColor=vec4(value,value,value,1); }"
            }
        ).map_err(error)?;
        Ok(Self {
            vertices: VertexBuffer::new(display, &vertices).map_err(error)?,
            program,
        })
    }
    // Framebuffer coordinates do not need integer precision beyond f32.
    #[allow(clippy::cast_precision_loss)]
    pub(crate) fn draw(
        &self,
        target: &mut glium::Frame,
        dimensions: (u32, u32),
    ) -> Result<(), VideoSinkError> {
        target
            .draw(
                &self.vertices,
                NoIndices(PrimitiveType::TrianglesList),
                &self.program,
                &uniform! { viewport: [dimensions.0 as f32, dimensions.1 as f32] },
                &glium::DrawParameters::default(),
            )
            .map_err(error)
    }
}
fn error(e: impl std::fmt::Display) -> VideoSinkError {
    VideoSinkError::Backend(e.to_string())
}
// Each row has five pixels, with the left pixel in bit four.
fn glyph(byte: u8) -> [u8; 7] {
    match byte {
        b'A' => [14, 17, 17, 31, 17, 17, 17],
        b'B' => [30, 17, 17, 30, 17, 17, 30],
        b'C' => [14, 17, 16, 16, 16, 17, 14],
        b'D' => [30, 17, 17, 17, 17, 17, 30],
        b'E' => [31, 16, 16, 30, 16, 16, 31],
        b'F' => [31, 16, 16, 30, 16, 16, 16],
        b'G' => [14, 17, 16, 23, 17, 17, 14],
        b'H' => [17, 17, 17, 31, 17, 17, 17],
        b'I' => [14, 4, 4, 4, 4, 4, 14],
        b'J' => [7, 2, 2, 2, 18, 18, 12],
        b'K' => [17, 18, 20, 24, 20, 18, 17],
        b'L' => [16, 16, 16, 16, 16, 16, 31],
        b'M' => [17, 27, 21, 21, 17, 17, 17],
        b'N' => [17, 25, 21, 19, 17, 17, 17],
        b'O' => [14, 17, 17, 17, 17, 17, 14],
        b'P' => [30, 17, 17, 30, 16, 16, 16],
        b'Q' => [14, 17, 17, 17, 21, 18, 13],
        b'R' => [30, 17, 17, 30, 20, 18, 17],
        b'S' => [15, 16, 16, 14, 1, 1, 30],
        b'T' => [31, 4, 4, 4, 4, 4, 4],
        b'U' => [17, 17, 17, 17, 17, 17, 14],
        b'V' => [17, 17, 17, 17, 17, 10, 4],
        b'W' => [17, 17, 17, 21, 21, 21, 10],
        b'X' => [17, 17, 10, 4, 10, 17, 17],
        b'Y' => [17, 17, 10, 4, 4, 4, 4],
        b'Z' => [31, 1, 2, 4, 8, 16, 31],
        b'0' => [14, 17, 19, 21, 25, 17, 14],
        b'1' => [4, 12, 4, 4, 4, 4, 14],
        b'2' => [14, 17, 1, 2, 4, 8, 31],
        b'3' => [30, 1, 1, 14, 1, 1, 30],
        b'4' => [2, 6, 10, 18, 31, 2, 2],
        b'5' => [31, 16, 16, 30, 1, 1, 30],
        b'6' => [14, 16, 16, 30, 17, 17, 14],
        b'7' => [31, 1, 2, 4, 8, 8, 8],
        b'8' => [14, 17, 17, 14, 17, 17, 14],
        b'9' => [14, 17, 17, 15, 1, 1, 14],
        _ => [0; 7],
    }
}
