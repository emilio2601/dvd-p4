//! Native kiosk graphics. Text is rasterized from an installed host font.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use crate::video::VideoSinkError;
use ab_glyph::{Font, FontArc, ScaleFont, point};
use glium::index::{NoIndices, PrimitiveType};
use glium::texture::{MipmapsOption, RawImage2d, Texture2d};
use glium::{Surface, implement_vertex, program, uniform};

type Display = glium::Display<glium::glutin::surface::WindowSurface>;
fn error(e: impl std::fmt::Display) -> VideoSinkError {
    VideoSinkError::Backend(e.to_string())
}

/// Player-owned screens; DVD menus remain part of the disc presentation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Screen {
    Empty,
    Reading,
    Stopped,
    Open,
    Ejecting,
    Error,
    CssKeyRequired,
    Saver,
    Playback,
}

#[derive(Clone, Copy)]
struct Vertex {
    position: [f32; 2],
}
implement_vertex!(Vertex, position);

/// A 720 × 480 design canvas, scaled to the output's physical 4:3 picture.
pub struct KioskUi {
    font: FontArc,
    vertices: glium::VertexBuffer<Vertex>,
    program: glium::Program,
    text: Texture2d,
    screen: Screen,
    panel_size: [f32; 2],
}
impl KioskUi {
    /// Loads the host font and graphics resources.
    /// # Errors
    /// Returns a font or graphics error.
    pub fn new(display: &Display) -> Result<Self, VideoSinkError> {
        let font = std::env::var_os("DVDP4_UI_FONT")
            .map(std::path::PathBuf::from)
            .into_iter()
            .chain(
                [
                    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
                    "/System/Library/Fonts/Supplemental/Arial Bold.ttf",
                    "C:/Windows/Fonts/arialbd.ttf",
                ]
                .map(std::path::PathBuf::from),
            )
            .filter_map(|p| std::fs::read(p).ok())
            .find_map(|b| FontArc::try_from_vec(b).ok())
            .ok_or_else(|| error("UI font unavailable; set DVDP4_UI_FONT to a TrueType font"))?;
        let vertices = glium::VertexBuffer::new(
            display,
            &[
                Vertex {
                    position: [-1., -1.],
                },
                Vertex {
                    position: [1., -1.],
                },
                Vertex {
                    position: [-1., 1.],
                },
                Vertex { position: [1., 1.] },
            ],
        )
        .map_err(error)?;
        let vertex = "ATTR vec2 position; VARY vec2 uv; void main(){uv=position*vec2(0.5,-0.5)+0.5; gl_Position=vec4(position,0,1);}";
        let program = program!(display,
            140 => { vertex: &format!("#version 140\n#define ATTR in\n#define VARY out\n{vertex}"),
                fragment: &format!("#version 140\n#define VARY in\n#define TEX texture\n#define OUT color\nout vec4 color;\n{FRAGMENT}") },
            100 es => { vertex: &format!("#version 100\n#define ATTR attribute\n#define VARY varying\n{vertex}"),
                fragment: &format!("#version 100\nprecision mediump float;\n#define VARY varying\n#define TEX texture2D\n#define OUT gl_FragColor\n{FRAGMENT}") }
        ).map_err(error)?;
        let text = texture(display, vec![0; 720 * 480 * 4])?;
        Ok(Self {
            font,
            vertices,
            program,
            text,
            screen: Screen::Empty,
            panel_size: [0., 0.],
        })
    }

    /// Replaces text only when the screen or playback readout changes.
    /// # Errors
    /// Returns a texture upload error.
    pub fn update(
        &mut self,
        display: &Display,
        screen: Screen,
        detail: &str,
        selected: usize,
    ) -> Result<(), VideoSinkError> {
        self.screen = screen;
        let mut pixels = vec![0; 720 * 480 * 4];
        let mut text = Text {
            font: &self.font,
            pixels: &mut pixels,
        };
        if screen == Screen::Playback {
            let mut width = 0_f32;
            let mut bottom = 0_f32;
            for (i, line) in detail.lines().take(3).enumerate() {
                let size = if i == 0 { 29. } else { 23. };
                let y = if i == 0 {
                    56.
                } else {
                    97. + (i - 1) as f32 * 34.
                };
                let color = if i == 0 {
                    [213, 239, 183]
                } else {
                    [231, 240, 245]
                };
                width = width.max(text.width(line, size));
                bottom = y + size + 17.;
                text.line(line, 65., y, size, false, false, color);
            }
            self.panel_size = [width + 42., bottom - 38.];
        } else if screen == Screen::Saver {
            text.line("DVD", 110., 65., 72., true, true, [190, 220, 255]);
        } else {
            let (label, message) = match screen {
                Screen::Empty => ("NO DISC", "INSERT A DISC"),
                Screen::Reading => ("READING", "READING DISC"),
                Screen::Stopped => ("STOP", ""),
                Screen::Open => ("OPEN", "INSERT NEXT DISC"),
                Screen::Ejecting => ("EJECT", "EJECTING DISC"),
                Screen::Error => ("CHECK DISC", "UNABLE TO PLAY"),
                Screen::CssKeyRequired => ("ENCRYPTED DVD", "CSS KEY REQUIRED"),
                _ => unreachable!(),
            };
            let width = text.width(label, 23.);
            text.line(label, 666. - width, 44., 23., false, false, [215, 231, 251]);
            text.line("DVD", 360., 125., 112., true, true, [232, 241, 255]);
            text.line("V I D E O", 360., 229., 23., true, false, [215, 231, 251]);
            text.line(message, 360., 373., 29., true, false, [242, 244, 239]);
            if screen == Screen::Stopped {
                let choices = ["RESUME", "START OVER", "DVD MENU", "EJECT"];
                let positions = [119., 278., 459., 606.];
                for (i, (choice, x)) in choices.into_iter().zip(positions).enumerate() {
                    if i == selected {
                        let half = (text.width(choice, 19.) * 0.5) as usize;
                        for y in 447..451 {
                            for px in (x as usize - half)..(x as usize + half) {
                                text.pixels[(y * 720 + px) * 4..(y * 720 + px) * 4 + 4]
                                    .copy_from_slice(&[213, 239, 183, 255]);
                            }
                        }
                    }
                    text.line(
                        choice,
                        x,
                        419.,
                        19.,
                        true,
                        false,
                        if i == selected {
                            [213, 239, 183]
                        } else {
                            [179, 202, 234]
                        },
                    );
                }
            } else {
                text.line(detail, 360., 424., 19., true, false, [190, 210, 238]);
            }
        }
        self.text = texture(display, pixels)?;
        Ok(())
    }

    /// Draws without swapping, so playback retains its scheduled field cadence.
    /// # Errors
    /// Returns a graphics error.
    pub fn draw(
        &self,
        target: &mut impl Surface,
        seconds: f32,
        pixel_aspect: (u32, u32),
    ) -> Result<(), VideoSinkError> {
        let (w, h) = target.get_dimensions();
        let physical = w as f32 * pixel_aspect.0 as f32 / pixel_aspect.1 as f32 / h.max(1) as f32;
        let scale = if physical > 4. / 3. {
            [physical / (4. / 3.), 1.]
        } else {
            [1., (4. / 3.) / physical]
        };
        let mode = match self.screen {
            Screen::Saver => 2_i32,
            Screen::Playback => 3,
            Screen::Reading => 1,
            _ => 0,
        };
        target
            .draw(
                &self.vertices,
                NoIndices(PrimitiveType::TriangleStrip),
                &self.program,
                &uniform! { lettering: &self.text, mode: mode, time: seconds, scale: scale, panel_size: self.panel_size },
                &glium::DrawParameters {
                    blend: glium::Blend::alpha_blending(),
                    ..Default::default()
                },
            )
            .map_err(error)
    }
}
fn texture(display: &Display, pixels: Vec<u8>) -> Result<Texture2d, VideoSinkError> {
    Texture2d::with_mipmaps(
        display,
        RawImage2d::from_raw_rgba(pixels, (720, 480)),
        MipmapsOption::NoMipmap,
    )
    .map_err(error)
}
struct Text<'a> {
    font: &'a FontArc,
    pixels: &'a mut [u8],
}
impl Text<'_> {
    fn width(&self, value: &str, size: f32) -> f32 {
        let font = self.font.as_scaled(size * 1.16);
        value
            .chars()
            .map(|c| font.h_advance(font.glyph_id(c)))
            .sum()
    }
    #[allow(clippy::too_many_arguments)]
    fn line(
        &mut self,
        value: &str,
        x: f32,
        y: f32,
        size: f32,
        centered: bool,
        italic: bool,
        color: [u8; 3],
    ) {
        let font = self.font.as_scaled(size * 1.16);
        let mut pen = if centered {
            x - self.width(value, size) * 0.5
        } else {
            x
        };
        for c in value.chars() {
            let mut glyph = font.scaled_glyph(c);
            glyph.position = point(pen, y + font.ascent());
            pen += font.h_advance(glyph.id);
            if let Some(outline) = self.font.outline_glyph(glyph) {
                let bounds = outline.px_bounds();
                outline.draw(|gx, gy, coverage| {
                    let (Ok(gx), Ok(gy)) = (i32::try_from(gx), i32::try_from(gy)) else {
                        return;
                    };
                    let py = bounds.min.y as i32 + gy;
                    let skew = if italic {
                        ((y + size - py as f32) * 0.19) as i32
                    } else {
                        0
                    };
                    let px = bounds.min.x as i32 + gx + skew;
                    if (0..720).contains(&px) && (0..480).contains(&py) {
                        let p = (py as usize * 720 + px as usize) * 4;
                        self.pixels[p..p + 3].copy_from_slice(&color);
                        self.pixels[p + 3] = self.pixels[p + 3].max((coverage * 255.) as u8);
                    }
                });
            }
        }
    }
}
const FRAGMENT: &str = r"
VARY vec2 uv;
uniform sampler2D lettering;
uniform int mode;
uniform float time;
uniform vec2 scale;
uniform vec2 panel_size;
void main(){
 vec2 p=((uv-0.5)*scale+0.5)*vec2(720,480);
 if(p.x<0.0||p.x>720.0||p.y<0.0||p.y>480.0){OUT=vec4(0,0,0,mode==3?0.0:1.0);return;}
 vec4 base;
 vec2 tp=p;
 if(mode==3){
   if(p.x<44.0||p.x>44.0+panel_size.x||p.y<38.0||p.y>38.0+panel_size.y){OUT=vec4(0);return;}
   base=vec4(0.024,0.114,0.322,0.94);
   if(p.x<49.0)base=vec4(0.53,0.73,0.91,1);
 }else if(mode==2){
   base=vec4(0.008,0.02,0.035,1);
   vec2 travel=vec2(490,330);
   vec2 offset=20.0+travel-abs(mod(time*vec2(39,27),2.0*travel)-travel);
   tp=p-offset+vec2(0,50);
 }else{
   vec3 top=vec3(0.024,0.078,0.318), mid=vec3(0.078,0.235,0.569), bottom=vec3(0.008,0.051,0.18);
   vec3 rgb=p.y<240.0?mix(top,mid,p.y/240.0):mix(mid,bottom,(p.y-240.0)/240.0);
   float glow=max(0.0,1.0-length((p-vec2(355,270))/310.0));
   rgb=mix(rgb,vec3(0.306,0.62,0.922),glow*0.43);
   for(int i=0;i<4;i++){
     float n=float(i);vec2 q=p-vec2(360,290.0+n*13.0);q.x+=q.y*0.08;
     float ring=abs(length(q/vec2(260.0+n*32.0,46.0+n*8.0))-1.0);
     rgb=mix(rgb,vec3(0.68,0.80,1),0.10*(1.0-smoothstep(0.006,0.025,ring)));
   }
   vec2 d=(p-vec2(360,302))/vec2(1.125,mode==1?1.0:0.23);
   float r=mode==1?34.0:113.0;float dist=length(d);
   float mask=(1.0-smoothstep(r-1.0,r+1.0,dist))*smoothstep(r*0.12-1.0,r*0.12+1.0,dist);
   float a=atan(d.y,d.x)-(mode==1?time*1.57:0.0);
   vec3 chrome=mix(vec3(0.24,0.32,0.42),vec3(0.88,0.95,0.97),pow(0.5+0.5*cos(a*2.0),2.0));
   chrome+=vec3(0.01,0.04,0.08)*sin(a*3.0);
   chrome+=0.12*(1.0-smoothstep(0.0,1.5,abs(dist-r*0.31)));
   rgb=mix(rgb,chrome,mask);base=vec4(rgb,1);
 }
 vec4 t=vec4(0);
 if(tp.x>=0.0&&tp.x<720.0&&tp.y>=0.0&&tp.y<480.0)t=TEX(lettering,tp/vec2(720,480));
 if(mode==2)t.rgb*=0.78+0.22*cos(vec3(0,2,4)+floor(time/9.0));
 OUT=vec4(mix(base.rgb,t.rgb,t.a),max(base.a,t.a));
}
";
