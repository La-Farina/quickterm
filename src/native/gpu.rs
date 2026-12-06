// SPDX-License-Identifier: GPL-3.0-or-later
// QGSP and QuickTerm contributors, 2026.
use super::engine::Graphic;
use super::{Anchor, marker_at};
use qgsp::image::Image;

use fontdue::Font;
use miniquad::*;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

const ATLAS: u32 = 1024;
const BATCH: usize = 4096;

const BG: [f32; 4] = [0.045, 0.05, 0.06, 1.0];
const FG: [f32; 4] = [0.88, 0.90, 0.92, 1.0];

const WHITE_UV: [f32; 4] = [
    0.5 / ATLAS as f32,
    0.5 / ATLAS as f32,
    0.5 / ATLAS as f32,
    0.5 / ATLAS as f32,
];

const VERTEX_SHADER: &str = r#"
#version 100
attribute vec2 a_pos;
attribute vec2 a_uv;
attribute vec4 a_color;

uniform vec2 viewport;

varying vec2 uv;
varying vec4 tint;

void main() {
    gl_Position = vec4(
        a_pos.x / viewport.x * 2.0 - 1.0,
        1.0 - a_pos.y / viewport.y * 2.0,
        0.0, 1.0
    );

    uv = a_uv;
    tint = a_color;
}
"#;

const FRAGMENT_SHADER: &str = r#"
#version 100
precision mediump float;

uniform sampler2D tex;
uniform float glyph_mask;

varying vec2 uv;
varying vec4 tint;

void main() {
    
    vec4 sample_color = texture2D(tex, uv);

    vec3 rgb = mix(
        sample_color.rgb,
        vec3(1.0),
        glyph_mask
    );

    gl_FragColor = vec4(rgb, sample_color.a) * tint;

}
"#;

#[repr(C)]
#[derive(Clone, Copy)]
struct Vertex {
    position: [f32; 2],
    uv: [f32; 2],
    color: [f32; 4],
}

#[derive(Clone, Copy)]
struct Glyph {
    uv: [f32; 4],
    width: f32,
    height: f32,
    xmin: f32,
    ymin: f32,
}

struct Texture {
    handle: TextureId,
    source: Arc<Image>,
    revision: u64,
}

pub struct Gpu {
    ctx: Box<dyn RenderingBackend>,
    pipeline: Pipeline,
    vbo: BufferId,
    ibo: BufferId,
    atlas: TextureId,
    font: Font,
    font_size: f32,

    pub cell_w: u32,
    pub cell_h: u32,

    baseline: f32,
    atlas_x: u32,
    atlas_y: u32,
    atlas_row: u32,

    glyphs: HashMap<char, Option<Glyph>>,
    textures: BTreeMap<u64, Texture>,

    backgrounds: Vec<Vertex>,
    foregrounds: Vec<Vertex>,
    images: Vec<Vertex>,

    trace: bool,
}

impl Gpu {
    pub fn new(font: Font, font_size: f32) -> Self {
        let mut ctx = window::new_rendering_backend();

        let shader = ctx
            .new_shader(
                ShaderSource::Glsl {
                    vertex: VERTEX_SHADER,
                    fragment: FRAGMENT_SHADER,
                },
                ShaderMeta {
                    images: vec!["tex".into()],
                    uniforms: UniformBlockLayout {
                        uniforms: vec![
                            UniformDesc::new("viewport", UniformType::Float2),
                            UniformDesc::new("glyph_mask", UniformType::Float1),
                        ],
                    },
                },
            )
            .expect("QGSP shader compilation failed");

        let pipeline = ctx.new_pipeline(
            &[BufferLayout::default()],
            &[
                VertexAttribute::new("a_pos", VertexFormat::Float2),
                VertexAttribute::new("a_uv", VertexFormat::Float2),
                VertexAttribute::new("a_color", VertexFormat::Float4),
            ],
            shader,
            PipelineParams {
                color_blend: Some(BlendState::new(
                    Equation::Add,
                    BlendFactor::Value(BlendValue::SourceAlpha),
                    BlendFactor::OneMinusValue(BlendValue::SourceAlpha),
                )),
                ..Default::default()
            },
        );

        let vbo = ctx.new_buffer(
            BufferType::VertexBuffer,
            BufferUsage::Stream,
            BufferSource::empty::<Vertex>(BATCH * 4),
        );

        let mut indices = Vec::with_capacity(BATCH * 6);

        for i in 0..BATCH {
            let b = (i * 4) as u16;

            indices.extend_from_slice(&[b, b + 1, b + 2, b, b + 2, b + 3]);
        }

        let ibo = ctx.new_buffer(
            BufferType::IndexBuffer,
            BufferUsage::Immutable,
            BufferSource::slice(&indices),
        );

        let mut pixels = vec![0u8; (ATLAS * ATLAS) as usize];
        pixels[0] = 255;

        let atlas = ctx.new_texture_from_data_and_format(
            &pixels,
            TextureParams {
                width: ATLAS,
                height: ATLAS,
                format: TextureFormat::Alpha,
                min_filter: FilterMode::Nearest,
                mag_filter: FilterMode::Nearest,
                ..Default::default()
            },
        );

        drop(pixels);

        let cell_w = font.metrics('M', font_size).advance_width.ceil().max(1.0) as u32;

        let metrics = font
            .horizontal_line_metrics(font_size)
            .expect("Font has no line metrics");

        let cell_h = metrics.new_line_size.ceil().max(1.0) as u32 + 2;

        Self {
            ctx,
            pipeline,
            vbo,
            ibo,
            atlas,
            font,
            font_size,
            cell_w,
            cell_h,
            baseline: metrics.ascent.ceil() + 1.0,
            atlas_x: 1,
            atlas_y: 1,
            atlas_row: 0,
            glyphs: HashMap::new(),
            textures: BTreeMap::new(),
            backgrounds: Vec::new(),
            foregrounds: Vec::new(),
            images: Vec::new(),
            trace: std::env::var_os("QGSP_TRACE").is_some(),
        }
    }

    fn glyph(&mut self, c: char) -> Option<Glyph> {
        if let Some(glyph) = self.glyphs.get(&c) {
            return *glyph;
        }

        if self.glyphs.len() >= 8192 {
            return None;
        }

        let (metrics, coverage) = self.font.rasterize(c, self.font_size);

        let w = metrics.width as u32;
        let h = metrics.height as u32;

        if w == 0 || h == 0 {
            self.glyphs.insert(c, None);
            return None;
        }

        if self.atlas_x + w + 1 > ATLAS {
            self.atlas_x = 1;
            self.atlas_y += self.atlas_row + 1;
            self.atlas_row = 0;
        }

        if w + 2 > ATLAS || self.atlas_y + h + 1 > ATLAS {
            self.glyphs.insert(c, None);
            return None;
        }

        let x = self.atlas_x;
        let y = self.atlas_y;

        let pixels = coverage;
        self.ctx
            .texture_update_part(self.atlas, x as i32, y as i32, w as i32, h as i32, &pixels);

        self.atlas_x += w + 1;
        self.atlas_row = self.atlas_row.max(h);

        let a = ATLAS as f32;

        let glyph = Glyph {
            uv: [
                x as f32 / a,
                y as f32 / a,
                (x + w) as f32 / a,
                (y + h) as f32 / a,
            ],
            width: w as f32,
            height: h as f32,
            xmin: metrics.xmin as f32,
            ymin: metrics.ymin as f32,
        };

        self.glyphs.insert(c, Some(glyph));

        Some(glyph)
    }

    fn sync_textures(&mut self, graphics: &[Graphic]) {
        let ctx = &mut self.ctx;

        self.textures.retain(|id, texture| {
            let keep = graphics
                .iter()
                .any(|graphic| graphic.id == *id && Arc::ptr_eq(&graphic.image, &texture.source));

            if !keep {
                ctx.delete_texture(texture.handle);
            }

            keep
        });

        for graphic in graphics {
            let image = &graphic.image;
            if let Some(texture) = self.textures.get_mut(&graphic.id) {
                if texture.revision != image.revision() {
                    match image.rgba() {
                        Ok(pixels) => {
                            let revision = image.revision();
                            self.ctx.texture_update_part(texture.handle, 0, 0, image.width as i32, image.height as i32, &pixels);
                            texture.revision = revision;
                        }
                        Err(error) => eprintln!("GIF texture update failed: {error}"),
                    }
                }
                continue;
            }

            let pixels = match image.rgba() {
                Ok(pixels) => pixels,
                Err(error) => {
                    eprintln!("GPU upload failed: {error}");
                    continue;
                }
            };

            let revision = image.revision();
            let handle =
                self.ctx
                    .new_texture_from_rgba8(image.width as u16, image.height as u16, &pixels);

            drop(pixels);

            let released = image.release_pixels();

            if self.trace {
                eprintln!("CPU pixels released: {} bytes", released);
            }

            self.ctx
                .texture_set_filter(handle, FilterMode::Linear, MipmapFilterMode::None);

            if self.trace {
                eprintln!(
                    "GPU upload: id={} {}x{}",
                    graphic.id, image.width, image.height,
                );
            }

            self.textures.insert(
                graphic.id,
                Texture {
                    handle,
                    source: Arc::clone(image),
                    revision,
                },
            );
        }
    }

    pub fn render(
        &mut self,
        screen: &vt100::Screen,
        graphics: &[Graphic],
        anchors: &HashMap<u32, Anchor>,
    ) {
        let (width, height) = window::screen_size();

        if width <= 0.0 || height <= 0.0 {
            return;
        }

        self.sync_textures(graphics);

        self.backgrounds.clear();
        self.foregrounds.clear();

        let (rows, cols) = screen.size();
        let cw = self.cell_w as f32;
        let ch = self.cell_h as f32;

        let mut visible = Vec::new();

        for row in 0..rows {
            let marker = marker_at(screen, row);

            if let Some(token) = marker {
                if let Some(anchor) = anchors.get(&token) {
                    visible.push((row, anchor));
                }
            }

            for col in 0..cols {
                let Some(cell) = screen.cell(row, col) else {
                    continue;
                };

                let x = col as f32 * cw;
                let y = row as f32 * ch;

                let mut fg = color(cell.fgcolor(), FG);
                let mut bg = color(cell.bgcolor(), BG);

                if cell.inverse() {
                    std::mem::swap(&mut fg, &mut bg);
                }

                if bg != BG {
                    quad(&mut self.backgrounds, [x, y, cw, ch], WHITE_UV, bg);
                }

                if marker.is_some() && col < 2 {
                    continue;
                }

                for c in cell.contents().chars() {
                    if c == ' ' {
                        continue;
                    }

                    if let Some(g) = self.glyph(c) {
                        quad(
                            &mut self.foregrounds,
                            [
                                x + g.xmin,
                                y + self.baseline - g.ymin - g.height,
                                g.width,
                                g.height,
                            ],
                            g.uv,
                            fg,
                        );
                    }
                }

                if cell.underline() {
                    quad(
                        &mut self.foregrounds,
                        [x, y + ch - 2.0, cw, 1.0],
                        WHITE_UV,
                        fg,
                    );
                }
            }
        }

        if !screen.hide_cursor() && screen.scrollback() == 0 {
            let (r, c) = screen.cursor_position();

            quad(
                &mut self.foregrounds,
                [c as f32 * cw, r as f32 * ch + ch - 2.0, cw, 2.0],
                WHITE_UV,
                FG,
            );
        }

        self.ctx
            .begin_default_pass(PassAction::clear_color(BG[0], BG[1], BG[2], 1.0));

        self.ctx.apply_pipeline(&self.pipeline);

        self.ctx
            .apply_uniforms(UniformsSource::table(&[width, height, 1.0f32]));

        batch(
            &mut *self.ctx,
            self.vbo,
            self.ibo,
            self.atlas,
            &self.backgrounds,
        );

        self.ctx
            .apply_uniforms(UniformsSource::table(&[width, height, 0.0f32]));

        for graphic in graphics {
            let Some(texture) = self.textures.get(&graphic.id) else {
                continue;
            };

            self.images.clear();

            let tint = [1.0, 1.0, 1.0, graphic.alpha];

            if graphic.inline() {
                for (row, anchor) in &visible {
                    if anchor.id != graphic.id {
                        continue;
                    }

                    let Some(source) = anchor.image.upgrade() else {
                        continue;
                    };

                    if !Arc::ptr_eq(&source, &graphic.image) {
                        continue;
                    }

                    let h = (anchor.height - anchor.offset).min(self.cell_h);

                    let v0 = anchor.offset as f32 / anchor.height as f32;

                    let v1 = (anchor.offset + h) as f32 / anchor.height as f32;

                    quad(
                        &mut self.images,
                        [0.0, *row as f32 * ch, anchor.width as f32, h as f32],
                        [0.0, v0, 1.0, v1],
                        tint,
                    );
                }
            } else {
                quad(
                    &mut self.images,
                    [
                        graphic.x as f32,
                        graphic.y as f32,
                        graphic.width as f32,
                        graphic.height as f32,
                    ],
                    [0.0, 0.0, 1.0, 1.0],
                    tint,
                );
            }

            batch(
                &mut *self.ctx,
                self.vbo,
                self.ibo,
                texture.handle,
                &self.images,
            );
        }

        self.ctx
            .apply_uniforms(UniformsSource::table(&[width, height, 1.0f32]));

        batch(
            &mut *self.ctx,
            self.vbo,
            self.ibo,
            self.atlas,
            &self.foregrounds,
        );

        self.ctx.end_render_pass();
        self.ctx.commit_frame();
    }
}

fn quad(out: &mut Vec<Vertex>, rect: [f32; 4], uv: [f32; 4], color: [f32; 4]) {
    let [x, y, w, h] = rect;
    let [u0, v0, u1, v1] = uv;

    out.extend_from_slice(&[
        Vertex {
            position: [x, y],
            uv: [u0, v0],
            color,
        },
        Vertex {
            position: [x + w, y],
            uv: [u1, v0],
            color,
        },
        Vertex {
            position: [x + w, y + h],
            uv: [u1, v1],
            color,
        },
        Vertex {
            position: [x, y + h],
            uv: [u0, v1],
            color,
        },
    ]);
}

fn batch(
    ctx: &mut dyn RenderingBackend,
    vbo: BufferId,
    ibo: BufferId,
    texture: TextureId,
    vertices: &[Vertex],
) {
    for chunk in vertices.chunks(BATCH * 4) {
        ctx.buffer_update(vbo, BufferSource::slice(chunk));

        ctx.apply_bindings_from_slice(&[vbo], ibo, &[texture]);

        ctx.draw(0, (chunk.len() / 4 * 6) as i32, 1);
    }
}

pub(super) fn color(value: vt100::Color, default: [f32; 4]) -> [f32; 4] {
    let (r, g, b) = match value {
        vt100::Color::Default => return default,

        vt100::Color::Rgb(r, g, b) => (r, g, b),

        vt100::Color::Idx(i) => {
            const ANSI: [(u8, u8, u8); 16] = [
                (0, 0, 0),
                (205, 49, 49),
                (13, 188, 121),
                (229, 229, 16),
                (36, 114, 200),
                (188, 63, 188),
                (17, 168, 205),
                (229, 229, 229),
                (102, 102, 102),
                (241, 76, 76),
                (35, 209, 139),
                (245, 245, 67),
                (59, 142, 234),
                (214, 112, 214),
                (41, 184, 219),
                (255, 255, 255),
            ];

            if i < 16 {
                ANSI[i as usize]
            } else if i < 232 {
                let n = (i - 16) as usize;
                let levels = [0, 95, 135, 175, 215, 255];

                (levels[n / 36], levels[n / 6 % 6], levels[n % 6])
            } else {
                let gray = 8 + (i - 232) * 10;
                (gray, gray, gray)
            }
        }
    };

    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0]
}
