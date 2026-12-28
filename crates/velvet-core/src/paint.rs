//! Paint: layout boxes → Vello scene (backgrounds, gradients, radius clips,
//! shadows via Vello's native blurred rounded rects, borders, images, text).

use crate::css::Pseudo;
use crate::dom::Dom;
use crate::layout::{BoxGeometry, LayoutResult, ParagraphPaint};
use crate::style::{ComputedStyle, Display, Overflow, Position};
use crate::values::{BackgroundImage, ClipPath, GradientDesc, GradientKind, LenPct};
use kurbo::{Affine, Rect, RoundedRect, Shape};
use peniko::color::DynamicColor;
use std::collections::HashMap;

use crate::dom::NodeId;

pub struct PaintCx<'a> {
    pub dom: &'a Dom,
    pub styles: &'a HashMap<NodeId, ComputedStyle>,
    pub pseudo_styles: &'a HashMap<(NodeId, Pseudo), ComputedStyle>,
    pub layout: &'a LayoutResult,
    pub images: &'a HashMap<String, peniko::ImageBrush>,
    pub scroll_offsets: &'a HashMap<NodeId, (f32, f32)>,
    pub viewport: (f32, f32),
    pub dpr_scale: f32,
}

pub struct HitBox {
    pub node: NodeId,
    pub rect: Rect,
}

struct Frame {
    transform: Affine,
    scroll: (f32, f32),
}

/// Paint the whole document into a Vello scene. Records hit boxes for input.
pub fn paint(cx: &PaintCx, scene: &mut vello::Scene, hit_boxes: &mut Vec<HitBox>) {
    let root_el = match cx.dom.element_children(cx.dom.document).next() {
        Some(r) => r,
        None => return,
    };
    let mut frame = Frame {
        transform: Affine::IDENTITY,
        scroll: (0.0, 0.0),
    };
    paint_node(cx, scene, hit_boxes, root_el, &mut frame);
}

fn paint_node(
    cx: &PaintCx,
    scene: &mut vello::Scene,
    hit: &mut Vec<HitBox>,
    node: NodeId,
    frame: &mut Frame,
) {
    let Some(style) = cx.styles.get(&node) else {
        return;
    };
    if style.display == Display::None || style.visibility_hidden {
        return;
    }
    let Some(&geom) = cx.layout.geometry.get(&node) else {
        return;
    };

    let (sx, sy) = if matches!(style.overflow_y, Overflow::Scroll | Overflow::Auto) {
        cx.scroll_offsets.get(&node).copied().unwrap_or((0.0, 0.0))
    } else {
        (0.0, 0.0)
    };

    // Local transform.
    let mut local = frame.transform;
    if !style.transform.0.is_empty() {
        let m = crate::anim::transform_matrix(&style.transform, geom.w, geom.h);
        let origin = transform_origin_px(style, &geom);
        local = local
            * Affine::translate((origin.0 as f64, origin.1 as f64))
            * m
            * Affine::translate((-origin.0 as f64, -origin.1 as f64));
    }

    let pushed_opacity = style.opacity < 1.0;
    if pushed_opacity {
        scene.push_layer(
            peniko::Fill::NonZero,
            peniko::BlendMode::new(peniko::Mix::Normal, peniko::Compose::SrcOver),
            style.opacity,
            local,
            &Rect::new(-1.0e6, -1.0e6, 1.0e6, 1.0e6),
        );
    }

    // Own visuals (shadows, background, border) in border-box space.
    paint_box_visuals(scene, style, &geom, local, frame.scroll);

    let radius = radius_px(style, &geom);
    let clips_children = !matches!(style.overflow_x, Overflow::Visible)
        || !matches!(style.overflow_y, Overflow::Visible);
    let border = Rect::new(
        (geom.x + frame.scroll.0) as f64,
        (geom.y + frame.scroll.1) as f64,
        (geom.x + frame.scroll.0 + geom.w) as f64,
        (geom.y + frame.scroll.1 + geom.h) as f64,
    );
    let rounded = RoundedRect::from_rect(border, (radius.max(0.0) as f64));
    if clips_children {
        scene.push_clip_layer(peniko::Fill::NonZero, local, &rounded);
    }

    // Images (replaced content).
    if cx.dom.node(node).tag() == "img" {
        let src = cx
            .dom
            .node(node)
            .element()
            .and_then(|e| e.attr("src"))
            .unwrap_or("");
        if let Some(img) = cx.images.get(src) {
            let content_x = geom.x + style.padding[3].resolve(geom.w) + frame.scroll.0;
            let content_y = geom.y + style.padding[0].resolve(geom.w) + frame.scroll.1;
            let content_w =
                (geom.w - style.padding[3].resolve(geom.w) - style.padding[1].resolve(geom.w))
                    .max(0.0);
            let content_h =
                (geom.h - style.padding[0].resolve(geom.w) - style.padding[2].resolve(geom.w))
                    .max(0.0);
            let iw = img.image.width as f32;
            let ih = img.image.height as f32;
            let (dw, dh, dx, dy) = object_fit(style, content_w, content_h, iw, ih);
            let t = local
                * Affine::translate(((content_x + dx) as f64, (content_y + dy) as f64))
                * Affine::scale_non_uniform((dw / iw.max(1.0)) as f64, (dh / ih.max(1.0)) as f64);
            scene.draw_image(img, t);
        }
    }

    // Children in z-index order.
    let children: Vec<NodeId> = cx.dom.element_children(node).collect();
    let mut sorted: Vec<NodeId> = children;
    sorted.sort_by_key(|&c| {
        let z = cx.styles.get(&c).map(|s| s.z_index).unwrap_or(0);
        (
            if z < 0 {
                -1
            } else if z > 0 {
                1
            } else {
                0
            },
            c,
        )
    });
    let mut child_frame = Frame {
        transform: local,
        scroll: if matches!(style.position, Position::Fixed) {
            (0.0, 0.0)
        } else {
            (frame.scroll.0 + sx, frame.scroll.1 + sy)
        },
    };
    for child in &sorted {
        paint_node(cx, scene, hit, *child, &mut child_frame);
    }

    // Text paragraphs (inline content paints above earlier siblings' blocks).
    for para in &cx.layout.paragraphs {
        if para.owner == node {
            draw_paragraph(scene, para, local);
        }
    }

    if clips_children {
        scene.pop_layer();
    }
    if pushed_opacity {
        scene.pop_layer();
    }

    if !style.pointer_events_none {
        hit.push(HitBox { node, rect: border });
    }
}

fn paragraph_belongs_to(
    cx: &PaintCx,
    para: &ParagraphPaint,
    node: NodeId,
    geom: &BoxGeometry,
) -> bool {
    let _ = cx;
    // Paragraph position must lie inside this node's border box. Check the
    // tightest containing node by walking up? v0.1: direct containment.
    para.pos.0 >= geom.x - 0.5
        && para.pos.0 <= geom.x + geom.w + 0.5
        && para.pos.1 >= geom.y - 0.5
        && para.pos.1 <= geom.y + geom.h + 0.5
        && cx.styles.contains_key(&node)
}

fn object_fit(style: &ComputedStyle, cw: f32, ch: f32, iw: f32, ih: f32) -> (f32, f32, f32, f32) {
    use crate::style::ObjectFit::*;
    if iw <= 0.0 || ih <= 0.0 {
        return (cw, ch, 0.0, 0.0);
    }
    match style.object_fit {
        Fill => (cw, ch, 0.0, 0.0),
        None => (iw, ih, 0.0, 0.0),
        Contain | ScaleDown => {
            let s = (cw / iw).min(ch / ih);
            let w = iw * s;
            let h = ih * s;
            (w, h, (cw - w) / 2.0, (ch - h) / 2.0)
        }
        Cover => {
            let s = (cw / iw).max(ch / ih);
            let w = iw * s;
            let h = ih * s;
            (
                (cw.max(w)),
                (ch.max(h)),
                -(w - cw).max(0.0) / 2.0,
                -(h - ch).max(0.0) / 2.0,
            )
        }
    }
}

pub fn draw_paragraph(scene: &mut vello::Scene, para: &ParagraphPaint, transform: Affine) {
    let base = transform * Affine::translate((para.pos.0 as f64, para.pos.1 as f64));
    let styles = para.layout.styles();
    let mut line_no = 0u32;
    for line in para.layout.lines() {
        if para.clamp > 0 && line_no >= para.clamp {
            break;
        }
        for item in line.items() {
            if let parley::PositionedLayoutItem::GlyphRun(glyph_run) = item {
                let run = glyph_run.run();
                let style_idx = glyph_run.style_index() as usize;
                let brush = styles
                    .get(style_idx)
                    .map(|s| s.brush.0)
                    .unwrap_or(peniko::Color::from_rgba8(0, 0, 0, 255));
                // positioned_glyphs() accumulates advances and bakes in the run
                // offset + baseline, so only the paragraph transform is needed.
                scene
                    .draw_glyphs(run.font())
                    .transform(base)
                    .font_size(run.font_size())
                    .brush(&brush)
                    .draw(
                        peniko::Fill::NonZero,
                        glyph_run.positioned_glyphs().map(|g| vello::Glyph {
                            id: g.id,
                            x: g.x,
                            y: g.y,
                        }),
                    );
            }
        }
        line_no += 1;
    }
}

fn paint_box_visuals(
    scene: &mut vello::Scene,
    style: &ComputedStyle,
    geom: &BoxGeometry,
    transform: Affine,
    scroll: (f32, f32),
) {
    let bx = (geom.x + scroll.0) as f64;
    let by = (geom.y + scroll.1) as f64;
    let rect = Rect::new(bx, by, bx + geom.w as f64, by + geom.h as f64);
    let radius = radius_px(style, geom);
    let rounded = RoundedRect::from_rect(rect, (radius.max(0.0) as f64));

    // Outer box-shadows: Vello's native gaussian blurred rounded rect.
    for sh in &style.shadows {
        if sh.inset {
            continue; // v0.1: inset approximated as faint border tint below
        }
        let spread_rect = Rect::new(
            rect.x0 + (sh.x - sh.spread) as f64,
            rect.y0 + (sh.y - sh.spread) as f64,
            rect.x1 + (sh.x + sh.spread) as f64,
            rect.y1 + (sh.y + sh.spread) as f64,
        );
        scene.draw_blurred_rounded_rect(
            transform,
            spread_rect,
            sh.color,
            radius.max(0.0) as f64,
            (sh.blur / 2.0).max(0.0) as f64,
        );
    }

    // Background layers.
    for layer in &style.background {
        if let Some(color) = layer.color {
            scene.fill(peniko::Fill::NonZero, transform, color, None, &rounded);
        }
        if let Some(BackgroundImage::Gradient(g)) = &layer.image {
            paint_gradient(scene, g, geom, radius, transform, scroll);
        }
    }

    // Border.
    let bw = style.border_width;
    if bw.iter().any(|w| *w > 0.0) {
        let uniform = bw[0] == bw[1] && bw[1] == bw[2] && bw[2] == bw[3];
        let colors_uniform = style.border_color.windows(2).all(|w| w[0] == w[1]);
        if uniform && colors_uniform && bw[0] > 0.0 {
            let half = (bw[0] / 2.0) as f64;
            let inner = Rect::new(
                rect.x0 + half,
                rect.y0 + half,
                rect.x1 - half,
                rect.y1 - half,
            );
            let rr = RoundedRect::from_rect(inner, ((radius - bw[0] / 2.0).max(0.0) as f64));
            scene.stroke(
                &kurbo::Stroke::new(bw[0] as f64),
                transform,
                style.border_color[0],
                None,
                &rr,
            );
        } else {
            for (i, seg) in edge_segments(rect, radius).iter().enumerate() {
                if bw[i] > 0.0 {
                    scene.stroke(
                        &kurbo::Stroke::new(bw[i] as f64),
                        transform,
                        style.border_color[i],
                        None,
                        &kurbo::Line::new((seg.0, seg.1), (seg.2, seg.3)),
                    );
                }
            }
        }
    }

    // clip-path on the box content.
    if let Some(cp) = &style.clip_path {
        if let Some(shape) = clip_shape(cp, geom) {
            scene.push_clip_layer(peniko::Fill::NonZero, transform, &shape);
            scene.pop_layer();
        }
    }
}

fn edge_segments(rect: Rect, radius: f32) -> [(f64, f64, f64, f64); 4] {
    let r = radius as f64;
    [
        (rect.x0 + r, rect.y0, rect.x1 - r, rect.y0),
        (rect.x1, rect.y0 + r, rect.x1, rect.y1 - r),
        (rect.x0 + r, rect.y1, rect.x1 - r, rect.y1),
        (rect.x0, rect.y0 + r, rect.x0, rect.y1 - r),
    ]
}

fn paint_gradient(
    scene: &mut vello::Scene,
    g: &GradientDesc,
    geom: &BoxGeometry,
    radius: f32,
    transform: Affine,
    scroll: (f32, f32),
) {
    let rect = Rect::new(0.0, 0.0, geom.w as f64, geom.h as f64);
    let rr = RoundedRect::from_rect(rect, (radius.max(0.0) as f64));
    let mut stops = peniko::ColorStops::new();
    for (off, c) in &g.stops {
        stops.push(peniko::ColorStop {
            offset: *off,
            color: DynamicColor::from(*c),
        });
    }
    let kind = match &g.kind {
        GradientKind::Linear { angle } => {
            let theta = *angle as f64;
            let dx = theta.sin();
            let dy = -theta.cos();
            let w = geom.w as f64;
            let h = geom.h as f64;
            let l = (w * dx.abs() + h * dy.abs()) / 2.0;
            let cx_ = w / 2.0;
            let cy_ = h / 2.0;
            peniko::GradientKind::Linear(peniko::LinearGradientPosition {
                start: kurbo::Point::new(cx_ - dx * l, cy_ - dy * l),
                end: kurbo::Point::new(cx_ + dx * l, cy_ + dy * l),
            })
        }
        GradientKind::Radial { .. } => {
            peniko::GradientKind::Radial(peniko::RadialGradientPosition {
                start_center: kurbo::Point::new(geom.w as f64 / 2.0, geom.h as f64 / 2.0),
                start_radius: 0.0,
                end_center: kurbo::Point::new(geom.w as f64 / 2.0, geom.h as f64 / 2.0),
                end_radius: (geom.w.max(geom.h) / 2.0) as f32,
            })
        }
        GradientKind::Conic { angle } => {
            peniko::GradientKind::Sweep(peniko::SweepGradientPosition {
                center: kurbo::Point::new(geom.w as f64 / 2.0, geom.h as f64 / 2.0),
                start_angle: *angle,
                end_angle: *angle + std::f32::consts::TAU,
            })
        }
    };
    let gradient = peniko::Gradient {
        kind,
        extend: peniko::Extend::Pad,
        interpolation_cs: g.interp,
        hue_direction: peniko::color::HueDirection::Shorter,
        interpolation_alpha_space: peniko::InterpolationAlphaSpace::Premultiplied,
        stops,
    };
    let t = transform * Affine::translate(((geom.x + scroll.0) as f64, (geom.y + scroll.1) as f64));
    scene.fill(peniko::Fill::NonZero, t, &gradient, None, &rr);
}

fn clip_shape(cp: &ClipPath, geom: &BoxGeometry) -> Option<kurbo::BezPath> {
    let res = |l: &LenPct, basis: f32| l.resolve(basis) as f64;
    Some(match cp {
        ClipPath::Inset(t, r, b, l) => Rect::new(
            res(l, geom.w),
            res(t, geom.h),
            geom.w as f64 - res(r, geom.w),
            geom.h as f64 - res(b, geom.h),
        )
        .to_path(0.1),
        ClipPath::Circle { radius, x, y } => kurbo::Circle::new(
            kurbo::Point::new(res(x, geom.w), res(y, geom.h)),
            res(radius, geom.w),
        )
        .to_path(0.1),
        ClipPath::Ellipse { rx, ry, x, y } => kurbo::Ellipse::new(
            kurbo::Point::new(res(x, geom.w), res(y, geom.h)),
            kurbo::Vec2::new(res(rx, geom.w), res(ry, geom.h)),
            0.0,
        )
        .to_path(0.1),
        ClipPath::Polygon(pts) => {
            let mut path = kurbo::BezPath::new();
            for (i, (px, py)) in pts.iter().enumerate() {
                let p = kurbo::Point::new(res(px, geom.w), res(py, geom.h));
                if i == 0 {
                    path.move_to(p);
                } else {
                    path.line_to(p);
                }
            }
            path.close_path();
            path
        }
    })
}

fn radius_px(style: &ComputedStyle, geom: &BoxGeometry) -> f32 {
    style
        .radius
        .iter()
        .map(|r| r.resolve(geom.w).min(geom.w / 2.0).min(geom.h / 2.0))
        .fold(0.0f32, |a, b| a.max(b))
}

fn transform_origin_px(style: &ComputedStyle, geom: &BoxGeometry) -> (f32, f32) {
    (
        style.transform_origin[0].resolve(geom.w),
        style.transform_origin[1].resolve(geom.h),
    )
}
