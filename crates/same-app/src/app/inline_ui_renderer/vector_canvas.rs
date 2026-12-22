//! Native GPUI Vector Canvas engine rendered via `canvas` + `PathBuilder`.
//!
//! Supports rectangles, circles, ellipses, lines, quadratic & cubic Bezier
//! curves, arrows, positioned text, linear gradients, opacity, and hierarchical
//! groups with 2D affine coordinate transforms (translate, scale, rotate, skew).

use super::theme_contrast::tone_graphic_color;
use gpui::{
    canvas, div, linear_color_stop, linear_gradient, point, px, AnyElement, Background, FontWeight,
    Hsla, InteractiveElement as _, IntoElement, ParentElement as _, PathBuilder, SharedString,
    Styled as _,
};
use gpui_component::Theme;
use same_ext_api::ui::UiCanvasPrimitive;
use std::f32::consts::PI;

pub const MAX_CANVAS_PRIMITIVES: usize = 512;

/// 2D affine transform matrix `[a, b, c, d, tx, ty]`:
/// `x' = a*x + c*y + tx`, `y' = b*x + d*y + ty`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform2D {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub tx: f32,
    pub ty: f32,
}

impl Default for Transform2D {
    fn default() -> Self {
        Self::identity()
    }
}

#[allow(dead_code)]
impl Transform2D {
    pub const fn identity() -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx: 0.0,
            ty: 0.0,
        }
    }

    pub const fn translate(tx: f32, ty: f32) -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx,
            ty,
        }
    }

    pub const fn scale(sx: f32, sy: f32) -> Self {
        Self {
            a: sx,
            b: 0.0,
            c: 0.0,
            d: sy,
            tx: 0.0,
            ty: 0.0,
        }
    }

    pub fn rotate_deg(degrees: f32) -> Self {
        let rad = degrees * PI / 180.0;
        let (s, c) = rad.sin_cos();
        Self {
            a: c,
            b: s,
            c: -s,
            d: c,
            tx: 0.0,
            ty: 0.0,
        }
    }

    pub fn then(self, other: Self) -> Self {
        Self {
            a: self.a * other.a + self.c * other.b,
            b: self.b * other.a + self.d * other.b,
            c: self.a * other.c + self.c * other.d,
            d: self.b * other.c + self.d * other.d,
            tx: self.a * other.tx + self.c * other.ty + self.tx,
            ty: self.b * other.tx + self.d * other.ty + self.ty,
        }
    }

    pub fn apply(self, x: f32, y: f32) -> (f32, f32) {
        (
            self.a * x + self.c * y + self.tx,
            self.b * x + self.d * y + self.ty,
        )
    }
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub enum VectorFill {
    Solid(Hsla),
    LinearGradient {
        angle_deg: f32,
        from: Hsla,
        to: Hsla,
    },
}

impl VectorFill {
    fn to_background(self, opacity: f32) -> Background {
        let op = opacity.clamp(0.0, 1.0);
        match self {
            Self::Solid(c) => Hsla { a: c.a * op, ..c }.into(),
            Self::LinearGradient {
                angle_deg,
                from,
                to,
            } => linear_gradient(
                angle_deg,
                linear_color_stop(
                    Hsla {
                        a: from.a * op,
                        ..from
                    },
                    0.0,
                ),
                linear_color_stop(Hsla { a: to.a * op, ..to }, 1.0),
            ),
        }
    }
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub enum VectorElement {
    Rect {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        fill: Option<VectorFill>,
        stroke: Option<(Hsla, f32)>,
        opacity: f32,
    },
    Circle {
        cx: f32,
        cy: f32,
        radius: f32,
        fill: Option<VectorFill>,
        stroke: Option<(Hsla, f32)>,
        opacity: f32,
    },
    Ellipse {
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        fill: Option<VectorFill>,
        stroke: Option<(Hsla, f32)>,
        opacity: f32,
    },
    Line {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        stroke: Hsla,
        stroke_width: f32,
        dashed: bool,
        opacity: f32,
    },
    Bezier {
        x1: f32,
        y1: f32,
        cx1: f32,
        cy1: f32,
        cx2: f32,
        cy2: f32,
        x2: f32,
        y2: f32,
        stroke: Hsla,
        stroke_width: f32,
        opacity: f32,
    },
    Arrow {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        stroke: Hsla,
        stroke_width: f32,
        head_size: f32,
        opacity: f32,
    },
    Text {
        x: f32,
        y: f32,
        text: String,
        color: Hsla,
        bold: bool,
        opacity: f32,
    },
    Group {
        transform: Transform2D,
        opacity: f32,
        children: Vec<VectorElement>,
    },
}

#[derive(Debug, Clone)]
pub struct VectorScene {
    pub width: f32,
    pub height: f32,
    pub elements: Vec<VectorElement>,
}

impl VectorScene {
    /// Converts `same_ext_api::UiCanvasPrimitive` list into a `VectorScene`
    /// using WCAG-protected theme tone colors.
    pub fn from_ui_canvas(
        width: u16,
        height: u16,
        primitives: &[UiCanvasPrimitive],
        theme: &Theme,
    ) -> Self {
        let elements = primitives
            .iter()
            .take(MAX_CANVAS_PRIMITIVES)
            .map(|p| match p {
                UiCanvasPrimitive::Line {
                    x1,
                    y1,
                    x2,
                    y2,
                    tone,
                } => VectorElement::Line {
                    x1: *x1 as f32,
                    y1: *y1 as f32,
                    x2: *x2 as f32,
                    y2: *y2 as f32,
                    stroke: tone_graphic_color(*tone, theme),
                    stroke_width: 2.0,
                    dashed: false,
                    opacity: 1.0,
                },
                UiCanvasPrimitive::Rect {
                    x,
                    y,
                    width,
                    height,
                    tone,
                } => {
                    let c = tone_graphic_color(*tone, theme);
                    VectorElement::Rect {
                        x: *x as f32,
                        y: *y as f32,
                        width: *width as f32,
                        height: *height as f32,
                        fill: Some(VectorFill::Solid(c.opacity(0.22))),
                        stroke: Some((c, 1.5)),
                        opacity: 1.0,
                    }
                }
                UiCanvasPrimitive::Circle { x, y, radius, tone } => {
                    let c = tone_graphic_color(*tone, theme);
                    VectorElement::Circle {
                        cx: *x as f32,
                        cy: *y as f32,
                        radius: *radius as f32,
                        fill: Some(VectorFill::Solid(c.opacity(0.28))),
                        stroke: Some((c, 1.5)),
                        opacity: 1.0,
                    }
                }
            })
            .collect();

        Self {
            width: (width as f32).clamp(32.0, 2048.0),
            height: (height as f32).clamp(32.0, 2048.0),
            elements,
        }
    }
}

#[derive(Debug, Clone)]
struct FlattenedText {
    x: f32,
    y: f32,
    text: String,
    color: Hsla,
    bold: bool,
    opacity: f32,
}

#[derive(Debug, Clone)]
enum PaintOp {
    Polygon {
        pts: Vec<(f32, f32)>,
        fill: Option<VectorFill>,
        stroke: Option<(Hsla, f32)>,
        opacity: f32,
    },
    Line {
        a: (f32, f32),
        b: (f32, f32),
        stroke: Hsla,
        width: f32,
        dashed: bool,
        opacity: f32,
    },
    CubicBezier {
        p0: (f32, f32),
        c1: (f32, f32),
        c2: (f32, f32),
        p1: (f32, f32),
        stroke: Hsla,
        width: f32,
        opacity: f32,
    },
}

fn flatten_elements(
    elements: &[VectorElement],
    xf: Transform2D,
    parent_opacity: f32,
    scale: f32,
    ops: &mut Vec<PaintOp>,
    texts: &mut Vec<FlattenedText>,
    budget: &mut usize,
) {
    for el in elements {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        let pt = |x: f32, y: f32| {
            let (tx, ty) = xf.apply(x, y);
            (tx * scale, ty * scale)
        };
        match el {
            VectorElement::Group {
                transform,
                opacity,
                children,
            } => {
                let next_xf = xf.then(*transform);
                let next_op = (parent_opacity * *opacity).clamp(0.0, 1.0);
                flatten_elements(children, next_xf, next_op, scale, ops, texts, budget);
            }
            VectorElement::Rect {
                x,
                y,
                width,
                height,
                fill,
                stroke,
                opacity,
            } => {
                let pts = vec![
                    pt(*x, *y),
                    pt(*x + *width, *y),
                    pt(*x + *width, *y + *height),
                    pt(*x, *y + *height),
                ];
                ops.push(PaintOp::Polygon {
                    pts,
                    fill: *fill,
                    stroke: *stroke,
                    opacity: (parent_opacity * *opacity).clamp(0.0, 1.0),
                });
            }
            VectorElement::Circle {
                cx,
                cy,
                radius,
                fill,
                stroke,
                opacity,
            } => {
                let steps = 28;
                let pts = (0..steps)
                    .map(|i| {
                        let a = (i as f32 / steps as f32) * 2.0 * PI;
                        pt(*cx + *radius * a.cos(), *cy + *radius * a.sin())
                    })
                    .collect();
                ops.push(PaintOp::Polygon {
                    pts,
                    fill: *fill,
                    stroke: *stroke,
                    opacity: (parent_opacity * *opacity).clamp(0.0, 1.0),
                });
            }
            VectorElement::Ellipse {
                cx,
                cy,
                rx,
                ry,
                fill,
                stroke,
                opacity,
            } => {
                let steps = 32;
                let pts = (0..steps)
                    .map(|i| {
                        let a = (i as f32 / steps as f32) * 2.0 * PI;
                        pt(*cx + *rx * a.cos(), *cy + *ry * a.sin())
                    })
                    .collect();
                ops.push(PaintOp::Polygon {
                    pts,
                    fill: *fill,
                    stroke: *stroke,
                    opacity: (parent_opacity * *opacity).clamp(0.0, 1.0),
                });
            }
            VectorElement::Line {
                x1,
                y1,
                x2,
                y2,
                stroke,
                stroke_width,
                dashed,
                opacity,
            } => {
                ops.push(PaintOp::Line {
                    a: pt(*x1, *y1),
                    b: pt(*x2, *y2),
                    stroke: *stroke,
                    width: (*stroke_width * scale).max(1.0),
                    dashed: *dashed,
                    opacity: (parent_opacity * *opacity).clamp(0.0, 1.0),
                });
            }
            VectorElement::Bezier {
                x1,
                y1,
                cx1,
                cy1,
                cx2,
                cy2,
                x2,
                y2,
                stroke,
                stroke_width,
                opacity,
            } => {
                ops.push(PaintOp::CubicBezier {
                    p0: pt(*x1, *y1),
                    c1: pt(*cx1, *cy1),
                    c2: pt(*cx2, *cy2),
                    p1: pt(*x2, *y2),
                    stroke: *stroke,
                    width: (*stroke_width * scale).max(1.0),
                    opacity: (parent_opacity * *opacity).clamp(0.0, 1.0),
                });
            }
            VectorElement::Arrow {
                x1,
                y1,
                x2,
                y2,
                stroke,
                stroke_width,
                head_size,
                opacity,
            } => {
                let a = pt(*x1, *y1);
                let b = pt(*x2, *y2);
                let op = (parent_opacity * *opacity).clamp(0.0, 1.0);
                ops.push(PaintOp::Line {
                    a,
                    b,
                    stroke: *stroke,
                    width: (*stroke_width * scale).max(1.0),
                    dashed: false,
                    opacity: op,
                });
                let dx = b.0 - a.0;
                let dy = b.1 - a.1;
                let len = (dx * dx + dy * dy).sqrt().max(1e-4);
                let ux = dx / len;
                let uy = dy / len;
                let nx = -uy;
                let ny = ux;
                let hs = (*head_size * scale).clamp(5.0, 18.0);
                ops.push(PaintOp::Polygon {
                    pts: vec![
                        b,
                        (
                            b.0 - ux * hs + nx * hs * 0.55,
                            b.1 - uy * hs + ny * hs * 0.55,
                        ),
                        (
                            b.0 - ux * hs - nx * hs * 0.55,
                            b.1 - uy * hs - ny * hs * 0.55,
                        ),
                    ],
                    fill: Some(VectorFill::Solid(*stroke)),
                    stroke: None,
                    opacity: op,
                });
            }
            VectorElement::Text {
                x,
                y,
                text,
                color,
                bold,
                opacity,
            } => {
                let (tx, ty) = pt(*x, *y);
                texts.push(FlattenedText {
                    x: tx,
                    y: ty,
                    text: text.clone(),
                    color: *color,
                    bold: *bold,
                    opacity: (parent_opacity * *opacity).clamp(0.0, 1.0),
                });
            }
        }
    }
}

/// Renders a `VectorScene` natively via GPUI `canvas` + `PathBuilder`.
pub fn render_vector_scene(
    id_prefix: &str,
    scene: &VectorScene,
    max_width: f32,
    theme: &Theme,
) -> AnyElement {
    let cap_w = max_width.clamp(160.0, 720.0);
    let scale = if scene.width > cap_w {
        cap_w / scene.width
    } else {
        1.0
    };
    let disp_w = (scene.width * scale).max(32.0);
    let disp_h = (scene.height * scale).clamp(32.0, 640.0);

    let mut ops = Vec::new();
    let mut texts = Vec::new();
    let mut budget = MAX_CANVAS_PRIMITIVES;
    flatten_elements(
        &scene.elements,
        Transform2D::identity(),
        1.0,
        scale,
        &mut ops,
        &mut texts,
        &mut budget,
    );

    let vec_canvas = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let at = |p: (f32, f32)| point(px(ox + p.0), px(oy + p.1));

            for op in &ops {
                match op {
                    PaintOp::Polygon {
                        pts,
                        fill,
                        stroke,
                        opacity,
                    } => {
                        if pts.len() < 3 {
                            continue;
                        }
                        if let Some(f) = fill {
                            let mut pb = PathBuilder::fill();
                            pb.move_to(at(pts[0]));
                            for p in &pts[1..] {
                                pb.line_to(at(*p));
                            }
                            pb.close();
                            if let Ok(path) = pb.build() {
                                window.paint_path(path, f.to_background(*opacity));
                            }
                        }
                        if let Some((col, w)) = stroke {
                            let mut pb = PathBuilder::stroke(px((*w * scale).max(1.0)));
                            pb.move_to(at(pts[0]));
                            for p in &pts[1..] {
                                pb.line_to(at(*p));
                            }
                            pb.close();
                            if let Ok(path) = pb.build() {
                                window.paint_path(
                                    path,
                                    Hsla {
                                        a: col.a * *opacity,
                                        ..*col
                                    },
                                );
                            }
                        }
                    }
                    PaintOp::Line {
                        a,
                        b,
                        stroke,
                        width,
                        dashed,
                        opacity,
                    } => {
                        let mut pb = PathBuilder::stroke(px(*width));
                        if *dashed {
                            pb = pb.dash_array(&[px(5.0), px(4.0)]);
                        }
                        pb.move_to(at(*a));
                        pb.line_to(at(*b));
                        if let Ok(path) = pb.build() {
                            window.paint_path(
                                path,
                                Hsla {
                                    a: stroke.a * *opacity,
                                    ..*stroke
                                },
                            );
                        }
                    }
                    PaintOp::CubicBezier {
                        p0,
                        c1,
                        c2,
                        p1,
                        stroke,
                        width,
                        opacity,
                    } => {
                        let mut pb = PathBuilder::stroke(px(*width));
                        pb.move_to(at(*p0));
                        pb.cubic_bezier_to(at(*p1), at(*c1), at(*c2));
                        if let Ok(path) = pb.build() {
                            window.paint_path(
                                path,
                                Hsla {
                                    a: stroke.a * *opacity,
                                    ..*stroke
                                },
                            );
                        }
                    }
                }
            }
        },
    )
    .w(px(disp_w))
    .h(px(disp_h));

    let mut stage = div()
        .relative()
        .w(px(disp_w))
        .h(px(disp_h))
        .overflow_hidden()
        .child(vec_canvas);

    for (idx, t_item) in texts.into_iter().enumerate() {
        stage = stage.child(
            div()
                .id(SharedString::from(format!("vc-txt-{id_prefix}-{idx}")))
                .absolute()
                .left(px(t_item.x))
                .top(px(t_item.y))
                .text_xs()
                .font_weight(if t_item.bold {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(Hsla {
                    a: t_item.color.a * t_item.opacity,
                    ..t_item.color
                })
                .child(t_item.text),
        );
    }

    div()
        .p_2()
        .rounded(px(8.0))
        .border_1()
        .border_color(theme.border)
        .bg(theme.sidebar)
        .child(stage)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transform2d_composes_translate_scale_and_rotate() {
        let xf = Transform2D::translate(10.0, 20.0)
            .then(Transform2D::scale(2.0, 3.0))
            .then(Transform2D::rotate_deg(90.0));
        // Rotate (1, 0) by 90 deg -> (0, 1); scale (2, 3) -> (0, 3); translate (10, 20) -> (10, 23)
        let (x, y) = xf.apply(1.0, 0.0);
        assert!((x - 10.0).abs() < 1e-4);
        assert!((y - 23.0).abs() < 1e-4);
    }

    #[test]
    fn flatten_respects_primitive_budget_and_nested_groups() {
        let color = gpui::rgb(0x69C8E8).into();
        let scene = VectorScene {
            width: 300.0,
            height: 200.0,
            elements: vec![VectorElement::Group {
                transform: Transform2D::translate(10.0, 5.0),
                opacity: 0.5,
                children: vec![
                    VectorElement::Ellipse {
                        cx: 50.0,
                        cy: 50.0,
                        rx: 30.0,
                        ry: 15.0,
                        fill: Some(VectorFill::LinearGradient {
                            angle_deg: 45.0,
                            from: color,
                            to: color,
                        }),
                        stroke: None,
                        opacity: 1.0,
                    },
                    VectorElement::Bezier {
                        x1: 0.0,
                        y1: 0.0,
                        cx1: 10.0,
                        cy1: 20.0,
                        cx2: 30.0,
                        cy2: 20.0,
                        x2: 40.0,
                        y2: 0.0,
                        stroke: color,
                        stroke_width: 2.0,
                        opacity: 1.0,
                    },
                    VectorElement::Arrow {
                        x1: 0.0,
                        y1: 0.0,
                        x2: 40.0,
                        y2: 20.0,
                        stroke: color,
                        stroke_width: 2.0,
                        head_size: 8.0,
                        opacity: 0.8,
                    },
                    VectorElement::Text {
                        x: 5.0,
                        y: 5.0,
                        text: "Label".into(),
                        color,
                        bold: true,
                        opacity: 1.0,
                    },
                ],
            }],
        };
        let mut ops = Vec::new();
        let mut texts = Vec::new();
        let mut budget = MAX_CANVAS_PRIMITIVES;
        flatten_elements(
            &scene.elements,
            Transform2D::identity(),
            1.0,
            1.0,
            &mut ops,
            &mut texts,
            &mut budget,
        );
        // Ellipse (1) + Bezier (1) + Arrow (line + head = 2) = 4 ops, 1 text
        assert_eq!(ops.len(), 4);
        assert_eq!(texts.len(), 1);
        assert_eq!(texts[0].x, 15.0);
        assert_eq!(texts[0].y, 10.0);
        assert!((texts[0].opacity - 0.5).abs() < 1e-6);
    }
}
