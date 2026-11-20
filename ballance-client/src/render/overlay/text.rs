use super::{Label, Overlay, inset_atlas_tile, vec4};
use crate::render::scene::SceneView;
use bevy::prelude::*;
use virtools_runtime::{
    assets::{
        parameter::{RECT, Value},
        table::{Cell, Table},
    },
    context::{Font, RenderBinding, SceneContext},
    parameters::ParameterContext,
};

const SCREEN: u32 = 1;
const CLIP: u32 = 4;
const WRAP: u32 = 32;
const JUSTIFIED: u32 = 64;
const SHOW_CARET: u32 = 512;
const FONT_SHADOW: u32 = 2;

pub(super) struct BoundText<'a> {
    value: Value,
    font: Option<&'a Font>,
    outputs: &'a [u32],
    style: Style,
}

#[derive(Default)]
struct Style {
    alignment: u32,
    flags: u32,
    margins: [f32; 4],
    offset: [f32; 2],
    indent: [f32; 2],
    caret_size: f32,
    proportional_leading: bool,
}

#[derive(Clone, Copy)]
struct Glyph {
    uv: [f32; 4],
    before: f32,
    advance: f32,
}

struct Line<'a> {
    text: &'a [u8],
    width: f32,
    starts_paragraph: bool,
}

fn pair(value: &Value) -> Option<[f32; 2]> {
    value.float_values().ok()?.try_into().ok()
}

impl<'a> BoundText<'a> {
    pub(super) fn read(
        binding: &'a RenderBinding,
        scene: &'a SceneContext,
        parameters: &ParameterContext,
        version: u32,
    ) -> Option<Self> {
        let read = |slot| parameters.read(*binding.inputs.get(slot)?).ok();
        let value = read(1)?;
        value.string().ok()?;
        let font = read(0)
            .and_then(|v| usize::try_from(v.as_int().ok()?).ok())
            .and_then(|id| scene.fonts.get(id));
        let flags = binding
            .locals
            .first()
            .and_then(|&id| parameters.read(id).ok())
            .and_then(|v| v.as_word().ok())
            .unwrap_or_default();
        Some(Self {
            value,
            font,
            outputs: if binding.immediate {
                &[]
            } else {
                &binding.outputs
            },
            style: Style {
                alignment: read(2).and_then(|v| v.as_word().ok()).unwrap_or_default(),
                flags,
                margins: read(3).as_ref().and_then(vec4).unwrap_or([2.; 4]),
                offset: read(4).as_ref().and_then(pair).unwrap_or_default(),
                indent: read(5).as_ref().and_then(pair).unwrap_or_default(),
                caret_size: read(7).and_then(|v| v.float().ok()).unwrap_or(0.1),
                proportional_leading: version >= 0x20000,
            },
        })
    }

    pub(super) fn for_overlay(bytes: &[u8], font: Option<&'a Font>, alignment: u32) -> Self {
        Self {
            value: Value::text(bytes),
            font,
            outputs: &[],
            style: Style {
                alignment,
                flags: SCREEN,
                margins: [2.; 4],
                ..Style::default()
            },
        }
    }

    pub(super) fn bytes(&self) -> &[u8] {
        self.value.string().unwrap_or_default()
    }

    pub(super) fn color(&self) -> [f32; 4] {
        self.font
            .and_then(|font| font.properties.get("start_color"))
            .and_then(vec4)
            .unwrap_or([1.; 4])
    }

    pub(super) fn draw(
        &self,
        scene: &SceneContext,
        parameters: &ParameterContext,
        view: &mut SceneView,
        images: &mut Assets<Image>,
        bounds: [f32; 4],
    ) -> Option<Vec<Overlay>> {
        let unicode = std::str::from_utf8(self.bytes())
            .ok()
            .filter(|text| text.chars().any(|ch| ch as u32 > 255));
        let font = self.font?;
        let table = font.properties.get("coordinates")?.object_id().ok()??;
        let table = scene.tables.get(&table)?;
        let image = view.overlay_image(scene, font.texture, images)?;
        let texture = images.get(&image)?;
        let texture_size = [texture.width(), texture.height()];
        let style = &self.style;
        let size = if style.flags & SCREEN != 0 {
            let driver = scene
                .system
                .drivers
                .get(scene.system.current_driver as usize)?;
            let mode = driver.modes.get(scene.system.current_mode as usize)?;
            [mode.width as f32, mode.height as f32]
        } else {
            texture_size.map(|n| n as f32)
        };
        let property =
            |name: &str, default| font.properties.get(name).and_then(pair).unwrap_or(default);
        let scale = property("scale", [1.; 2]);
        let size_glyph = [size[0] * scale[0], size[1] * scale[1]];
        let [leading, vertical_leading] = property("leading", [0.; 2]);
        let base = glyph(table, 0)?;
        let line_height = base.uv[3] * size_glyph[1];
        let [left, top, right, bottom] = [
            bounds[0] + style.margins[0],
            bounds[1] + style.margins[1],
            bounds[2] - style.margins[2],
            bounds[3] - style.margins[3],
        ];
        let wrap = style.flags & (WRAP | JUSTIFIED) != 0;
        if let Some(text) = unicode {
            let anchored = |min: f32, max: f32, flags: u32, offset: f32| match flags & 3 {
                1 => (min + offset, max),
                2 => (min, max + offset),
                _ => (min, max),
            };
            let indent = if style.alignment & 1 != 0 {
                style.indent[0] * base.uv[2] * size_glyph[0]
            } else {
                0.
            };
            let (l, r) = anchored(left, right, style.alignment, style.offset[0] + indent);
            let (t, b) = anchored(top, bottom, style.alignment >> 2, style.offset[1]);
            return Some(vec![Overlay {
                bounds: [
                    l.max(bounds[0]),
                    t.max(bounds[1]),
                    r.min(bounds[2]),
                    b.min(bounds[3]),
                ],
                image: None,
                uv: [0.; 4],
                color: [0.; 4],
                text: Some(Label {
                    text: text.replace('\x08', "|"),
                    color: self.color(),
                    size: line_height.max(1.),
                    alignment: style.alignment,
                    wrap,
                }),
            }]);
        }
        let space = glyph(table, b' ')?;
        let missing = glyph(table, b'?').unwrap_or(base);
        let leading = if style.proportional_leading {
            0.1 * size_glyph[0] * space.advance * leading
        } else {
            leading
        };
        let lookup = |byte| glyph(table, byte).unwrap_or(missing);
        let advance = |byte| {
            if matches!(byte, b'\r' | b'\x08') {
                0.
            } else {
                lookup(byte).advance * size_glyph[0] + leading
            }
        };
        let line_step = line_height + vertical_leading;
        let indent = [
            style.indent[0] * base.uv[2] * size_glyph[0],
            style.indent[1] * line_height,
        ];
        let zone_width = right - left;
        let lines = lines(self.bytes(), wrap, zone_width, indent[0], advance);
        let width = lines.iter().map(|line| line.width).fold(0., f32::max);
        let paragraphs = lines.iter().filter(|line| line.starts_paragraph).count();
        let height =
            line_step * lines.len() as f32 + indent[1] * paragraphs.saturating_sub(1) as f32;
        let text_y = align(top, bottom, height, style.alignment >> 2);
        let text_x = align(left, right, width, style.alignment);
        if !self.outputs.is_empty() {
            let outputs = [
                Value::floats(RECT, [text_x, text_y, text_x + width, text_y + height]),
                Value::integer(lines.len() as i32),
            ];
            for (&id, value) in self.outputs.iter().zip(outputs) {
                if parameters.read(id).is_ok_and(|current| current != value) {
                    let _ = parameters.write(id, value);
                }
            }
        }

        let clip = (style.flags & CLIP != 0).then_some([left, top, right, bottom]);
        let mut y = text_y;
        if style.alignment & 12 != 0 {
            y += style.offset[1];
        }
        let font_flags = font
            .properties
            .get("text_properties")
            .and_then(|value| value.as_word().ok())
            .unwrap_or_default();
        let shadow = font
            .properties
            .get("shadow_color")
            .and_then(vec4)
            .filter(|c| font_flags & FONT_SHADOW != 0 && c[3] > 0.);
        let mut glyphs = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            if i != 0 && line.starts_paragraph {
                y += indent[1];
            }
            let mut x = align(left, right, line.width, style.alignment);
            if style.alignment & 3 != 0 {
                x += style.offset[0];
            }
            if style.alignment & 1 != 0 && line.starts_paragraph {
                x += indent[0];
            }
            let justified = style.flags & JUSTIFIED != 0
                && lines.get(i + 1).is_some_and(|next| !next.starts_paragraph);
            let spaces = line.text.iter().filter(|&&b| b == b' ').count();
            let extra_space = if justified && spaces > 0 {
                x = left;
                (zone_width - line.width) / spaces as f32
            } else {
                0.
            };
            let mut draw_run = |mut x: f32, y: f32, size: [f32; 2], color, caret: bool| {
                for &byte in line.text {
                    if byte == b'\x08' && caret {
                        let height = line_height * style.caret_size.clamp(0., 1.);
                        glyphs.push(Overlay {
                            bounds: [
                                x,
                                y + line_height - height,
                                x + advance(b' '),
                                y + line_height,
                            ],
                            image: None,
                            color,
                            uv: [0.; 4],
                            text: None,
                        });
                    }
                    if !matches!(byte, b' ' | b'\r' | b'\x08') {
                        let glyph = lookup(byte);
                        let [u, v, w, h] = glyph.uv;
                        let left = x + glyph.before * size[0];
                        let mut uv = [u, v, u + w, v + h];
                        inset_atlas_tile(&mut uv, texture_size[0], texture_size[1]);
                        let rect = [left, y, left + w * size[0], y + h * size[1]];
                        if let Some((bounds, uv)) = crop(rect, uv, clip) {
                            glyphs.push(Overlay {
                                bounds,
                                image: Some(image.clone()),
                                uv,
                                color,
                                text: None,
                            });
                        }
                    }
                    if !matches!(byte, b'\r' | b'\x08') {
                        x += lookup(byte).advance * size[0] + leading;
                        if byte == b' ' {
                            x += extra_space;
                        }
                    }
                }
            };
            if let Some(color) = shadow {
                let scalar = |key, default| {
                    font.properties
                        .get(key)
                        .and_then(|v| v.float().ok())
                        .unwrap_or(default)
                };
                let distance = scalar("shadow_distance", 4.);
                let (sin, cos) = scalar("shadow_angle", 1.).sin_cos();
                let [sx, sy] = property("shadow_scale", scale);
                draw_run(
                    x - distance * cos,
                    y + distance * sin,
                    [size[0] * sx, size[1] * sy],
                    color,
                    false,
                );
            }
            draw_run(
                x,
                y,
                size_glyph,
                self.color(),
                style.flags & SHOW_CARET != 0,
            );
            y += line_step;
        }
        Some(glyphs)
    }
}

fn glyph(table: &Table, byte: u8) -> Option<Glyph> {
    let [
        Cell::Float(u),
        Cell::Float(v),
        Cell::Float(w),
        Cell::Float(before),
        Cell::Float(after),
        Cell::Float(h),
        ..,
    ] = table.rows.get(usize::from(byte))?.as_slice()
    else {
        return None;
    };
    Some(Glyph {
        uv: [*u, *v, *w, *h],
        before: *before,
        advance: before + w + after,
    })
}

fn align(start: f32, end: f32, length: f32, flags: u32) -> f32 {
    if flags & 1 != 0 {
        start
    } else if flags & 2 != 0 {
        end - length
    } else {
        (start + end - length) * 0.5
    }
}

fn lines(
    text: &[u8],
    wrap: bool,
    width: f32,
    indent: f32,
    advance: impl Fn(u8) -> f32,
) -> Vec<Line<'_>> {
    let mut result = Vec::new();
    for paragraph in text.split_inclusive(|&b| b == b'\n') {
        let mut rest = paragraph.strip_suffix(b"\n").unwrap_or(paragraph);
        let mut starts_paragraph = true;
        loop {
            let mut length = if starts_paragraph { indent } else { 0. };
            let mut last_space = None;
            let mut end = rest.len();
            let mut consumed = rest.len();
            for (i, &b) in rest.iter().enumerate() {
                if b == b' ' && i != 0 {
                    last_space = Some((i, length));
                }
                let next = length + advance(b);
                if wrap && i != 0 && next > width {
                    if let Some((space, space_width)) = last_space {
                        end = space;
                        length = space_width;
                        consumed = space + 1;
                    } else {
                        end = i;
                        consumed = i;
                    }
                    break;
                }
                length = next;
            }
            result.push(Line {
                text: &rest[..end],
                width: length,
                starts_paragraph,
            });
            rest = &rest[consumed..];
            if rest.is_empty() {
                break;
            }
            starts_paragraph = false;
        }
    }
    result
}

fn crop(bounds: [f32; 4], uv: [f32; 4], clip: Option<[f32; 4]>) -> Option<([f32; 4], [f32; 4])> {
    if bounds[0] >= bounds[2] || bounds[1] >= bounds[3] {
        return None;
    }
    let Some(clip) = clip else {
        return Some((bounds, uv));
    };
    let rect = [
        bounds[0].max(clip[0]),
        bounds[1].max(clip[1]),
        bounds[2].min(clip[2]),
        bounds[3].min(clip[3]),
    ];
    if rect[0] >= rect[2] || rect[1] >= rect[3] {
        return None;
    }
    let uv = std::array::from_fn(|i| {
        let axis = i % 2;
        let fraction = (rect[i] - bounds[axis]) / (bounds[axis + 2] - bounds[axis]);
        uv[axis] + fraction * (uv[axis + 2] - uv[axis])
    });
    Some((rect, uv))
}

#[cfg(test)]
mod tests {
    use super::lines;

    #[test]
    fn layout_preserves_blank_credit_lines_and_wraps_legacy_text() {
        let lines = lines(b"\n\nGr\xfcne Kugel\n", true, 5., 0., |_| 1.);
        assert_eq!(
            lines.iter().map(|line| line.text).collect::<Vec<_>>(),
            [b"".as_slice(), b"", b"Gr\xfcne", b"Kugel"]
        );
        assert!(lines[2].starts_paragraph);
        assert!(!lines[3].starts_paragraph);
    }
}
