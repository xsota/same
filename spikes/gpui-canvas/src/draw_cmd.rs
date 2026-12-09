use anyhow::{bail, Result};
use gpui::{
    fill, point, px, size, App, Bounds, Corners, Font, PathBuilder, Point, Rgba, SharedString,
    TextAlign, TextRun, Window,
};

pub const MAX_DRAW_COMMANDS: usize = 4096;

#[derive(Debug, Clone, Copy)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub fn to_gpui(self) -> Rgba {
        Rgba {
            r: f32::from(self.r) / 255.0,
            g: f32::from(self.g) / 255.0,
            b: f32::from(self.b) / 255.0,
            a: f32::from(self.a) / 255.0,
        }
    }
}

#[derive(Debug, Clone)]
pub enum DrawCmd {
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: Color,
    },
    Circle {
        cx: f32,
        cy: f32,
        radius: f32,
        color: Color,
    },
    Line {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        width: f32,
        color: Color,
    },
    Text {
        x: f32,
        y: f32,
        size: f32,
        color: Color,
        text: String,
    },
}

struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    fn read_u8(&mut self) -> Result<u8> {
        if self.remaining() < 1 {
            bail!("unexpected EOF reading u8 at offset {}", self.pos);
        }
        let v = self.buf[self.pos];
        self.pos += 1;
        Ok(v)
    }

    fn read_u16(&mut self) -> Result<u16> {
        if self.remaining() < 2 {
            bail!("unexpected EOF reading u16 at offset {}", self.pos);
        }
        let v = u16::from_le_bytes([self.buf[self.pos], self.buf[self.pos + 1]]);
        self.pos += 2;
        Ok(v)
    }

    fn read_f32(&mut self) -> Result<f32> {
        if self.remaining() < 4 {
            bail!("unexpected EOF reading f32 at offset {}", self.pos);
        }
        let bytes = [
            self.buf[self.pos],
            self.buf[self.pos + 1],
            self.buf[self.pos + 2],
            self.buf[self.pos + 3],
        ];
        self.pos += 4;
        let v = f32::from_le_bytes(bytes);
        if !v.is_finite() {
            bail!("non-finite f32 in draw command at offset {}", self.pos - 4);
        }
        Ok(v)
    }

    fn read_color(&mut self) -> Result<Color> {
        Ok(Color {
            r: self.read_u8()?,
            g: self.read_u8()?,
            b: self.read_u8()?,
            a: self.read_u8()?,
        })
    }

    fn read_str(&mut self) -> Result<String> {
        let len = usize::from(self.read_u16()?);
        if self.remaining() < len {
            bail!(
                "unexpected EOF reading string of len {len} at offset {}",
                self.pos
            );
        }
        let slice = &self.buf[self.pos..self.pos + len];
        self.pos += len;
        let s = std::str::from_utf8(slice)?;
        Ok(s.replace('\n', " "))
    }
}

pub fn decode_commands(buf: &[u8]) -> Result<Vec<DrawCmd>> {
    let mut cur = Cursor::new(buf);
    let mut cmds = Vec::with_capacity(32);

    while cur.remaining() > 0 {
        if cmds.len() >= MAX_DRAW_COMMANDS {
            bail!("draw command batch exceeded cap ({MAX_DRAW_COMMANDS})");
        }
        let tag = cur.read_u8()?;
        match tag {
            1 => {
                let x = cur.read_f32()?;
                let y = cur.read_f32()?;
                let w = cur.read_f32()?;
                let h = cur.read_f32()?;
                let color = cur.read_color()?;
                cmds.push(DrawCmd::Rect { x, y, w, h, color });
            }
            2 => {
                let cx = cur.read_f32()?;
                let cy = cur.read_f32()?;
                let radius = cur.read_f32()?;
                let color = cur.read_color()?;
                cmds.push(DrawCmd::Circle {
                    cx,
                    cy,
                    radius,
                    color,
                });
            }
            3 => {
                let x1 = cur.read_f32()?;
                let y1 = cur.read_f32()?;
                let x2 = cur.read_f32()?;
                let y2 = cur.read_f32()?;
                let width = cur.read_f32()?;
                let color = cur.read_color()?;
                cmds.push(DrawCmd::Line {
                    x1,
                    y1,
                    x2,
                    y2,
                    width,
                    color,
                });
            }
            4 => {
                let x = cur.read_f32()?;
                let y = cur.read_f32()?;
                let size = cur.read_f32()?;
                let color = cur.read_color()?;
                let text = cur.read_str()?;
                cmds.push(DrawCmd::Text {
                    x,
                    y,
                    size,
                    color,
                    text,
                });
            }
            other => bail!("unknown draw command tag {other} at offset {}", cur.pos - 1),
        }
    }

    Ok(cmds)
}

pub fn paint_commands(
    bounds: Bounds<gpui::Pixels>,
    cmds: &[DrawCmd],
    window: &mut Window,
    cx: &mut App,
) {
    let origin = bounds.origin;
    let default_font: Font = window.text_style().font();

    for cmd in cmds {
        match cmd {
            DrawCmd::Rect { x, y, w, h, color } => {
                if *w <= 0.0 || *h <= 0.0 {
                    continue;
                }
                let rect_bounds = Bounds::new(
                    Point::new(origin.x + px(*x), origin.y + px(*y)),
                    size(px(*w), px(*h)),
                );
                window.paint_quad(fill(rect_bounds, color.to_gpui()));
            }
            DrawCmd::Circle {
                cx: cx_pos,
                cy: cy_pos,
                radius,
                color,
            } => {
                if *radius <= 0.0 {
                    continue;
                }
                let d = *radius * 2.0;
                let circle_bounds = Bounds::new(
                    Point::new(
                        origin.x + px(*cx_pos - *radius),
                        origin.y + px(*cy_pos - *radius),
                    ),
                    size(px(d), px(d)),
                );
                let mut quad = fill(circle_bounds, color.to_gpui());
                quad.corner_radii = Corners::all(px(*radius));
                window.paint_quad(quad);
            }
            DrawCmd::Line {
                x1,
                y1,
                x2,
                y2,
                width,
                color,
            } => {
                let stroke_w = width.max(0.5);
                let mut builder = PathBuilder::stroke(px(stroke_w));
                builder.move_to(point(origin.x + px(*x1), origin.y + px(*y1)));
                builder.line_to(point(origin.x + px(*x2), origin.y + px(*y2)));
                if let Ok(path) = builder.build() {
                    window.paint_path(path, color.to_gpui());
                }
            }
            DrawCmd::Text {
                x,
                y,
                size: font_size,
                color,
                text,
            } => {
                if text.is_empty() || *font_size <= 0.0 {
                    continue;
                }
                let run = TextRun {
                    len: text.len(),
                    font: default_font.clone(),
                    color: color.to_gpui().into(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let shaped = window.text_system().shape_line(
                    SharedString::from(text.clone()),
                    px(*font_size),
                    &[run],
                    None,
                );
                let _ = shaped.paint(
                    point(origin.x + px(*x), origin.y + px(*y)),
                    px(*font_size * 1.25),
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
        }
    }
}
