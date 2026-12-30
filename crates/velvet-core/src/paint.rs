//! Paint: layout boxes → Vello scene (backgrounds with url layers + size /
//! position / repeat, gradients, radius clips, shadows incl. inset, borders,
//! images, engine-drawn form controls, text with decorations + shadows).

use crate::css::Pseudo;
use crate::dom::Dom;
use crate::layout::{BoxGeometry, LayoutResult, ParagraphPaint};
use crate::style::{ComputedStyle, Display, ElementState, Overflow, Position};
use crate::text::TextBrush;
use crate::values::{
    BackgroundImage, BgDim, BgRepeat, BgSize, ClipPath, GradientDesc, GradientKind, LenPct, Length,
};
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
    /// Form control values (input text, select selection, range/progress).
    pub values: &'a HashMap<NodeId, String>,
    /// User-action + control states (:checked, :disabled, focus...).
    pub states: &'a HashMap<NodeId, ElementState>,
    /// The focused node (caret drawing).
    pub focus: Option<NodeId>,
    /// Animation clock (caret blink).
    pub now: f64,
}

pub struct HitBox {
    pub node: NodeId,
    pub rect: Rect,
}

struct Frame {
    transform: Affine,
    /// Accumulated scroll translation applied to content (subtracting each
    /// scroller's scrollTop/Left, i.e. content moves up/left as the user
    /// scrolls down/right).
    scroll: (f32, f32),
    /// Screen-space content box (y0, y1) of the nearest ancestor scroll
    /// container — the scrollport sticky positioning resolves against.
    scrollport: (f32, f32),
}

/// Paint the whole document into a Vello scene. Records hit boxes for input.
pub fn paint(cx: &PaintCx, scene: &mut vello::Scene, hit_boxes: &mut Vec<HitBox>) {
    let root_el = match cx.dom.element_children(cx.dom.document).next() {
        Some(r) => r,
        None => return,
    };
    // CSS background propagation: the root element's background (falling back
    // to the body's) paints the whole canvas — overscrolled regions show it
    // instead of the render target's base color (the "white mess" below a
    // scrolled dark page).
    paint_canvas_background(cx, scene, root_el);
    let mut frame = Frame {
        transform: Affine::IDENTITY,
        scroll: (0.0, 0.0),
        scrollport: (0.0, cx.viewport.1),
    };
    paint_node(cx, scene, hit_boxes, root_el, &mut frame);
}

/// Fill the viewport with the propagated root/body background.
fn paint_canvas_background(cx: &PaintCx, scene: &mut vello::Scene, root_el: NodeId) {
    let style = match cx.styles.get(&root_el) {
        Some(s) if has_visible_background(s) => s.clone(),
        _ => {
            let body = cx
                .dom
                .element_children(root_el)
                .find(|c| cx.dom.node(*c).tag() == "body");
            match body.and_then(|b| cx.styles.get(&b)) {
                Some(s) if has_visible_background(s) => s.clone(),
                _ => return,
            }
        }
    };
    let geom = BoxGeometry {
        x: 0.0,
        y: 0.0,
        w: cx.viewport.0,
        h: cx.viewport.1,
    };
    for layer in &style.background {
        if let Some(color) = layer.color {
            scene.fill(
                peniko::Fill::NonZero,
                Affine::IDENTITY,
                color,
                None,
                &Rect::new(0.0, 0.0, geom.w as f64, geom.h as f64),
            );
        }
        if let Some(BackgroundImage::Gradient(g)) = &layer.image {
            paint_gradient(scene, g, &geom, 0.0, Affine::IDENTITY, (0.0, 0.0));
        }
    }
}

fn has_visible_background(style: &ComputedStyle) -> bool {
    style
        .background
        .iter()
        .any(|l| l.image.is_some() || l.color.map(|c| c.components[3] > 0.0).unwrap_or(false))
}

#[allow(clippy::too_many_lines)]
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

    // Scroll offsets apply to `overflow: scroll/auto` containers — and to
    // the root element, which always scrolls as a page even though its
    // computed overflow is `visible` (browsers scroll the viewport, not a
    // container). Offsets are scrollTop/scrollLeft: content translates by
    // MINUS the offset (scrolling down moves content up).
    let is_root_el = cx.dom.element_children(cx.dom.document).next() == Some(node);
    let (sx, sy) = if matches!(style.overflow_x, Overflow::Scroll | Overflow::Auto)
        || matches!(style.overflow_y, Overflow::Scroll | Overflow::Auto)
        || is_root_el
    {
        cx.scroll_offsets.get(&node).copied().unwrap_or((0.0, 0.0))
    } else {
        (0.0, 0.0)
    };

    // Sticky: pin the element inside the ancestor scrollport once the user
    // scrolls past it (top/bottom insets; left/right not supported).
    let mut sticky_shift = (0.0f32, 0.0f32);
    if style.position == Position::Sticky {
        if let Length::Px(top) = style.inset[0] {
            let base_y = geom.y + frame.scroll.1 - sy;
            let pin_y = frame.scrollport.0 + top;
            let max_y = (frame.scrollport.1 - geom.h).max(pin_y);
            sticky_shift.1 = (pin_y - base_y).clamp(0.0, (max_y - base_y).max(0.0));
        } else if let Length::Px(bottom) = style.inset[2] {
            let base_bottom = geom.y + geom.h + frame.scroll.1 - sy;
            sticky_shift.1 = (frame.scrollport.1 - bottom - base_bottom).max(0.0);
        }
    }
    // Fixed-position subtrees pin to the viewport (no scroll applies to
    // their box or content).
    let is_fixed = matches!(style.position, Position::Fixed);
    // The element's OWN box (background, border, clip, transform pivot) sits
    // at ancestor scroll + its sticky shift — NOT at its own scrollTop: an
    // inner scroll container's box stays put while only its content moves
    // (the whole box used to slide when you scrolled inside it). The root
    // element is the document itself: its box spans the document and scrolls
    // with it, like any other page content. A fixed box takes neither.
    let self_scroll = if is_fixed {
        (0.0f32, 0.0f32)
    } else if is_root_el {
        // The root box spans the document and scrolls WITH it.
        (
            frame.scroll.0 - sx + sticky_shift.0,
            frame.scroll.1 - sy + sticky_shift.1,
        )
    } else {
        (
            frame.scroll.0 + sticky_shift.0,
            frame.scroll.1 + sticky_shift.1,
        )
    };
    // Element-local scroll offset for its own content (children, text, pseudo
    // boxes): additionally subtract the element's own scrollTop/Left — but the
    // root branch above already folded its scroll into self_scroll, so
    // subtracting again moved the whole page by 2× scrollTop (the sticky
    // header computed its shift against a frame scrolled twice as far).
    let content_scroll = if is_fixed {
        (0.0, 0.0)
    } else if is_root_el {
        self_scroll
    } else {
        (self_scroll.0 - sx, self_scroll.1 - sy)
    };

    // Local transform. The pivot lives in the same space the box's visuals
    // fill in (absolute layout px + self scroll): composing it from bare
    // layout coordinates left the pivot behind when the page scrolled, so any
    // rotated/scaled element drifted away from its box while scrolling (the
    // checkbox ticks, brand dots and summary chevrons on the demo pages).
    let mut local = frame.transform;
    if !style.transform.0.is_empty() {
        let m = crate::anim::transform_matrix(&style.transform, geom.w, geom.h);
        let origin = transform_origin_px(style, &geom, self_scroll);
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

    // clip-path clips the element's own visuals AND its children.
    let clip_pushed = match &style.clip_path {
        Some(cp) if !matches!(cp, ClipPath::Inset(t, r, b, l) if is_zero_inset(t, r, b, l)) => {
            if let Some(shape) = clip_shape(cp, &geom) {
                // The shape is built in local box coords; offset via the transform.
                let clip_t = local
                    * Affine::translate((
                        (geom.x + self_scroll.0) as f64,
                        (geom.y + self_scroll.1) as f64,
                    ));
                scene.push_clip_layer(peniko::Fill::NonZero, clip_t, &shape);
                true
            } else {
                false
            }
        }
        _ => false,
    };

    // Own visuals (shadows, background, border) in border-box space.
    paint_box_visuals(cx, scene, style, &geom, local, self_scroll);

    // ::before box visual (its text paints with the paragraphs below).
    paint_pseudo_box(cx, scene, node, Pseudo::Before, local, content_scroll);

    let radius = radius_px(style, &geom);
    let clips_children = !matches!(style.overflow_x, Overflow::Visible)
        || !matches!(style.overflow_y, Overflow::Visible);
    let border = Rect::new(
        (geom.x + self_scroll.0) as f64,
        (geom.y + self_scroll.1) as f64,
        (geom.x + self_scroll.0 + geom.w) as f64,
        (geom.y + self_scroll.1 + geom.h) as f64,
    );
    let rounded = RoundedRect::from_rect(border, radius.max(0.0) as f64);
    if clips_children {
        scene.push_clip_layer(peniko::Fill::NonZero, local, &rounded);
    }

    // Engine-drawn form controls (before children so labels still paint).
    paint_form_control(cx, scene, node, style, &geom, local, self_scroll);

    // Images (replaced content).
    if cx.dom.node(node).tag() == "img" {
        let src = cx
            .dom
            .node(node)
            .element()
            .and_then(|e| e.attr("src"))
            .unwrap_or("");
        if let Some(img) = cx.images.get(src) {
            let content_x = geom.x + style.padding[3].resolve(geom.w) + content_scroll.0;
            let content_y = geom.y + style.padding[0].resolve(geom.w) + content_scroll.1;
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

    // Hit box: pushed BEFORE the children are painted, so the hit-box vector
    // is in paint order and `hit_test`'s reverse walk resolves topmost-first —
    // the innermost element painted over a point wins, exactly like a browser.
    // (Pushed after the children instead, the root would shadow everything
    // below it and taps would always land on the outermost element.)
    // Hit rects are screen-space: map the border box through the accumulated
    // transform (previously transformed elements hit-tested at their
    // untransformed position).
    if !style.pointer_events_none {
        hit.push(HitBox {
            node,
            rect: transform_rect_bbox(&local, border),
        });
    }

    // Children in stacking order: negative z-index, then in-flow / auto,
    // then positive z-index (approximate spec stacking within the context).
    let children: Vec<NodeId> = cx.dom.element_children(node).collect();
    let (neg, rest, pos) = split_z(children.iter().copied(), cx);
    // This element is a scroll container (or the root): its children resolve
    // sticky positions against its scrollport — the VISIBLE region, in screen
    // space. Adding the content scroll here moved the scrollport with the
    // content, so sticky headers pinned one scroll above the viewport and
    // disappeared the moment the user scrolled (the storefront page header
    // and the dashboard topbar both scrolled away instead of pinning).
    let scrollport = if is_root_el {
        // The page scroller's scrollport is the viewport itself (the root
        // box spans the whole document).
        (0.0f32, cx.viewport.1)
    } else if matches!(style.overflow_y, Overflow::Scroll | Overflow::Auto)
        || matches!(style.overflow_x, Overflow::Scroll | Overflow::Auto)
    {
        (
            geom.y + style.padding[0].resolve(geom.w),
            geom.y + geom.h - style.padding[2].resolve(geom.w),
        )
    } else {
        frame.scrollport
    };
    let mut child_frame = Frame {
        transform: local,
        scroll: content_scroll,
        scrollport,
    };
    for child in neg.iter().chain(rest.iter()).chain(pos.iter()) {
        paint_node(cx, scene, hit, *child, &mut child_frame);
    }

    // Text paragraphs (inline content paints above earlier siblings' blocks).
    // Inline text is content: it translates with the element's scroll offset
    // (previously it stayed put while boxes scrolled — the "white mess").
    for para in &cx.layout.paragraphs {
        if para.owner != node {
            continue;
        }
        match para.pseudo {
            Some(pseudo) => {
                if let Some(pstyle) = cx.pseudo_styles.get(&(node, pseudo)) {
                    draw_paragraph(scene, para, local, pstyle, content_scroll);
                }
            }
            None => draw_paragraph(scene, para, local, style, content_scroll),
        }
    }

    // ::after box visual.
    paint_pseudo_box(cx, scene, node, Pseudo::After, local, content_scroll);

    if clips_children {
        scene.pop_layer();
    }
    if clip_pushed {
        scene.pop_layer();
    }
    if pushed_opacity {
        scene.pop_layer();
    }
}

/// Paint a ::before/::after box (background, border, radius, own transform).
/// Its text, when any, is drawn through the paragraphs loop.
fn paint_pseudo_box(
    cx: &PaintCx,
    scene: &mut vello::Scene,
    node: NodeId,
    pseudo: Pseudo,
    parent_transform: Affine,
    scroll: (f32, f32),
) {
    let Some(pstyle) = cx.pseudo_styles.get(&(node, pseudo)) else {
        return;
    };
    let Some(geom) = cx.layout.pseudo_geometry.get(&(node, pseudo)) else {
        return;
    };
    let mut local = parent_transform;
    if !pstyle.transform.0.is_empty() {
        let m = crate::anim::transform_matrix(&pstyle.transform, geom.w, geom.h);
        // Pivot in the pseudo box's fill space (layout px + the content
        // scroll the box paints at): without the scroll, rotated pseudo
        // decorations (checkbox ticks, summary chevrons) drifted off their
        // box as the page scrolled.
        let origin = transform_origin_px(pstyle, geom, scroll);
        local = local
            * Affine::translate((origin.0 as f64, origin.1 as f64))
            * m
            * Affine::translate((-origin.0 as f64, -origin.1 as f64));
    }
    // Pseudo opacity (`.box::before { opacity: 0 }` hides a state tick until
    // its state rule raises it).
    let pushed_opacity = pstyle.opacity < 1.0;
    if pushed_opacity {
        let bounds = Rect::new(
            (geom.x + scroll.0 - 2.0) as f64,
            (geom.y + scroll.1 - 2.0) as f64,
            (geom.x + scroll.0 + geom.w + 2.0) as f64,
            (geom.y + scroll.1 + geom.h + 2.0) as f64,
        );
        scene.push_layer(
            peniko::Fill::NonZero,
            peniko::BlendMode::new(peniko::Mix::Normal, peniko::Compose::SrcOver),
            pstyle.opacity,
            local,
            &bounds,
        );
    }
    paint_box_visuals(cx, scene, pstyle, geom, local, scroll);
    if pushed_opacity {
        scene.pop_layer();
    }
}

fn is_zero_inset(t: &LenPct, r: &LenPct, b: &LenPct, l: &LenPct) -> bool {
    [t, r, b, l]
        .iter()
        .all(|v| matches!(v, LenPct::Px(0.0) | LenPct::Pct(0.0)))
}

/// Split children into (negative z, in-flow/auto, positioned ≥ 0) paint
/// passes. Positioned elements (sticky/fixed/absolute/relative, any z ≥ 0)
/// paint in the positioned layer AFTER all in-flow content — per CSS
/// painting order, a later static sibling must not cover an earlier sticky
/// header (the storefront header's translucent bar was painted over by the
/// product cards because positioned z=0 joined the in-flow pass).
fn split_z(
    children: impl Iterator<Item = NodeId>,
    cx: &PaintCx,
) -> (Vec<NodeId>, Vec<NodeId>, Vec<NodeId>) {
    let mut neg = Vec::new();
    let mut rest = Vec::new();
    let mut pos = Vec::new();
    for c in children {
        let (z, positioned) = cx
            .styles
            .get(&c)
            .map(|s| (s.z_index, s.position != Position::Static))
            .unwrap_or((0, false));
        if z < 0 {
            neg.push(c);
        } else if positioned {
            pos.push(c);
        } else {
            rest.push(c);
        }
    }
    neg.sort_by_key(|&c| cx.styles.get(&c).map(|s| s.z_index).unwrap_or(0));
    pos.sort_by_key(|&c| cx.styles.get(&c).map(|s| s.z_index).unwrap_or(0));
    (neg, rest, pos)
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

pub fn draw_paragraph(
    scene: &mut vello::Scene,
    para: &ParagraphPaint,
    transform: Affine,
    owner_style: &ComputedStyle,
    scroll: (f32, f32),
) {
    let base = transform
        * Affine::translate((
            (para.pos.0 + scroll.0) as f64,
            (para.pos.1 + scroll.1) as f64,
        ));
    let styles = para.layout.styles();
    // `-webkit-background-clip: text`: the last gradient layer paints the
    // glyphs (the box fill is skipped in paint_box_visuals). Gradient space
    // is the paragraph box: the base transform already sits at its origin.
    let clip_gradient = if owner_style.background_clip_text {
        owner_style
            .background
            .iter()
            .rev()
            .find_map(|l| match &l.image {
                Some(BackgroundImage::Gradient(g)) => Some(build_peniko_gradient(
                    g,
                    para.layout.width(),
                    para.layout.height(),
                )),
                _ => None,
            })
    } else {
        None
    };

    // Text shadows: draw offset copies beneath the text (hard shadow, no blur).
    let draw_runs =
        |scene: &mut vello::Scene, brush_override: Option<peniko::Color>, dx: f64, dy: f64| {
            let shadow_base = base * Affine::translate((dx, dy));
            let mut line_no = 0u32;
            for line in para.layout.lines() {
                if para.clamp > 0 && line_no >= para.clamp {
                    break;
                }
                for item in line.items() {
                    if let parley::PositionedLayoutItem::GlyphRun(glyph_run) = item {
                        let run = glyph_run.run();
                        let style_idx = glyph_run.style_index() as usize;
                        let color_brush = brush_override.unwrap_or_else(|| {
                            styles
                                .get(style_idx)
                                .map(|s| s.brush.0)
                                .unwrap_or(peniko::Color::from_rgba8(0, 0, 0, 255))
                        });
                        let sk = styles.get(style_idx).and_then(|s| s.strikethrough.clone());
                        let un = styles.get(style_idx).and_then(|s| s.underline.clone());
                        let baseline = glyph_run.baseline();
                        draw_decoration(scene, run, baseline, sk, shadow_base, true);
                        draw_decoration(scene, run, baseline, un, shadow_base, false);
                        // With background-clip: text the glyphs carry the
                        // gradient; otherwise the run's color brush.
                        let glyph_brush: peniko::BrushRef<'_> = match clip_gradient.as_ref() {
                            Some(g) => peniko::Brush::Gradient(g),
                            None => peniko::Brush::Solid(color_brush),
                        };
                        scene
                            .draw_glyphs(run.font())
                            .transform(shadow_base)
                            .font_size(run.font_size())
                            .brush(glyph_brush)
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
        };

    // Text shadows: a blur>0 shadow is approximated by a golden-angle spiral
    // of offset copies with split alpha (a single hard copy read as "ghost
    // text" under blurred headlines). blur=0 stays a single crisp copy.
    for sh in &owner_style.text_shadows {
        if sh.blur <= 0.5 {
            draw_runs(scene, Some(sh.color), sh.x as f64, sh.y as f64);
        } else {
            const SAMPLES: usize = 12;
            let r_max = sh.blur * 0.5;
            let golden = 2.399_963_2f64;
            for i in 0..SAMPLES {
                let t = ((i as f64 + 0.5) / SAMPLES as f64).sqrt();
                let ang = (i as f64) * golden;
                let off = (r_max * t as f32) as f64;
                let dx = sh.x as f64 + ang.cos() * off;
                let dy = sh.y as f64 + ang.sin() * off;
                let c = sh.color.multiply_alpha(1.0 / SAMPLES as f32);
                draw_runs(scene, Some(c), dx, dy);
            }
        }
    }
    draw_runs(scene, None, 0.0, 0.0);
    draw_overline(scene, para, base, owner_style);
}

/// Draw one underline/strikethrough decoration for a glyph run.
fn draw_decoration(
    scene: &mut vello::Scene,
    run: &parley::Run<TextBrush>,
    baseline: f32,
    decoration: Option<parley::Decoration<TextBrush>>,
    base: Affine,
    strike: bool,
) {
    let Some(dec) = decoration else {
        return;
    };
    let metrics = run.font_metrics();
    let (m_offset, m_size) = if strike {
        (metrics.strikethrough_offset, metrics.strikethrough_size)
    } else {
        (metrics.underline_offset, metrics.underline_size)
    };
    let offset = dec.offset.unwrap_or(m_offset);
    let size = dec.size.unwrap_or(m_size);
    let advance = run.advance() as f64;
    if advance <= 0.0 {
        return;
    }
    let top = baseline + offset;
    let rect = Rect::new(0.0, (top) as f64, advance, (top + size) as f64);
    scene.fill(peniko::Fill::NonZero, base, dec.brush.0, None, &rect);
}

/// `overline` is drawn above the first line (parley has no overline style).
fn draw_overline(
    scene: &mut vello::Scene,
    para: &ParagraphPaint,
    base: Affine,
    owner_style: &ComputedStyle,
) {
    if !owner_style.overline {
        return;
    }
    let Some(line) = para.layout.lines().next() else {
        return;
    };
    let metrics = line.metrics();
    let thickness = owner_style
        .decoration_thickness
        .unwrap_or((owner_style.font_size * 0.08).max(1.0));
    // Overline sits above the line's ascent (approx: baseline − 0.85em).
    let y = metrics.baseline - owner_style.font_size * 0.85 - thickness * 0.5;
    let rect = Rect::new(
        0.0,
        y as f64,
        metrics.advance as f64,
        (y + thickness) as f64,
    );
    scene.fill(
        peniko::Fill::NonZero,
        base,
        owner_style.underline_color,
        None,
        &rect,
    );
}

#[allow(clippy::too_many_lines)]
fn paint_box_visuals(
    cx: &PaintCx,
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
    let rounded = RoundedRect::from_rect(rect, radius.max(0.0) as f64);

    // Outer box-shadows: Vello's native gaussian blurred rounded rect.
    // CSS paints an OUTER shadow only outside the element's own border box —
    // the blurred rect otherwise also sits beneath a translucent (glass)
    // background and shows through it, turning glass panels black.
    let outer_shadows: Vec<&crate::values::Shadow> =
        style.shadows.iter().filter(|s| !s.inset).collect();
    if !outer_shadows.is_empty() {
        // Layer bounds: every shadow rect expanded generously by its blur.
        let mut bounds = rect;
        for sh in &outer_shadows {
            let grow = (sh.blur.max(1.0) * 3.0 + sh.spread.abs()) as f64;
            let r = Rect::new(
                rect.x0 + (sh.x - sh.spread) as f64 - grow,
                rect.y0 + (sh.y - sh.spread) as f64 - grow,
                rect.x1 + (sh.x + sh.spread) as f64 + grow,
                rect.y1 + (sh.y + sh.spread) as f64 + grow,
            );
            bounds = bounds.union(r);
        }
        scene.push_layer(
            peniko::Fill::NonZero,
            peniko::BlendMode::new(peniko::Mix::Normal, peniko::Compose::SrcOver),
            1.0,
            transform,
            &bounds,
        );
        for sh in &outer_shadows {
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
        // Punch the element's own border box out of the shadow layer.
        scene.push_layer(
            peniko::Fill::NonZero,
            peniko::BlendMode::new(peniko::Mix::Normal, peniko::Compose::DestOut),
            1.0,
            transform,
            &rounded.bounding_box(),
        );
        scene.fill(
            peniko::Fill::NonZero,
            transform,
            peniko::Color::BLACK,
            None,
            &rounded,
        );
        scene.pop_layer();
        scene.pop_layer();
    }

    // `filter: drop-shadow(...)` approximation: a blurred rect behind the box
    // (true alpha-shaped drop shadow needs a separate pass).
    for f in &style.filters {
        if let crate::values::FilterFn::Blur(_) = f {
            // blur() itself is approximated by leaving the element crisp.
        }
    }

    // Inset shadows: clip to the box, paint an expanded blurred shadow, then
    // punch out the inner area with a DestOut layer. Everything runs inside an
    // isolated SrcOver group — DestOut directly in the scene erased the PAGE
    // beneath the box (glass cards rendered near-black: the punched hole showed
    // the render target's base color through the translucent background).
    let inset_shadows: Vec<&crate::values::Shadow> =
        style.shadows.iter().filter(|s| s.inset).collect();
    if !inset_shadows.is_empty() {
        scene.push_clip_layer(peniko::Fill::NonZero, transform, &rounded);
        let mut group_bounds = rounded.bounding_box();
        for sh in &inset_shadows {
            let blur = sh.blur.max(1.0);
            let grow = (blur + sh.spread.abs() + sh.x.abs() + sh.y.abs()) as f64;
            group_bounds = group_bounds.union(Rect::new(
                rect.x0 - grow,
                rect.y0 - grow,
                rect.x1 + grow,
                rect.y1 + grow,
            ));
        }
        scene.push_layer(
            peniko::Fill::NonZero,
            peniko::BlendMode::new(peniko::Mix::Normal, peniko::Compose::SrcOver),
            1.0,
            transform,
            &group_bounds,
        );
        for sh in &inset_shadows {
            let blur = sh.blur.max(1.0);
            let outer = Rect::new(
                rect.x0 + sh.x as f64 - blur as f64 - sh.spread as f64,
                rect.y0 + sh.y as f64 - blur as f64 - sh.spread as f64,
                rect.x1 + sh.x as f64 + blur as f64 + sh.spread as f64,
                rect.y1 + sh.y as f64 + blur as f64 + sh.spread as f64,
            );
            scene.draw_blurred_rounded_rect(
                transform,
                outer,
                sh.color,
                radius.max(0.0) as f64,
                (blur / 2.0) as f64,
            );
            let inner = RoundedRect::from_rect(
                Rect::new(
                    rect.x0 + sh.spread as f64,
                    rect.y0 + sh.spread as f64,
                    rect.x1 - sh.spread as f64,
                    rect.y1 - sh.spread as f64,
                ),
                (radius - sh.spread).max(0.0) as f64,
            );
            scene.push_layer(
                peniko::Fill::NonZero,
                peniko::BlendMode::new(peniko::Mix::Normal, peniko::Compose::DestOut),
                1.0,
                transform,
                &inner.bounding_box(),
            );
            scene.fill(
                peniko::Fill::NonZero,
                transform,
                peniko::Color::BLACK,
                None,
                &inner,
            );
            scene.pop_layer();
        }
        scene.pop_layer();
        scene.pop_layer();
    }

    // Background layers.
    for layer in &style.background {
        if let Some(color) = layer.color {
            scene.fill(peniko::Fill::NonZero, transform, color, None, &rounded);
        }
        match &layer.image {
            // background-clip: text paints the gradient through the glyphs
            // (see draw_paragraph) instead of across the element box.
            Some(BackgroundImage::Gradient(g)) => {
                if !style.background_clip_text {
                    paint_gradient(scene, g, geom, radius, transform, scroll);
                }
            }
            Some(BackgroundImage::Url(url)) => {
                paint_bg_image(
                    cx, scene, style, geom, radius, transform, scroll, layer, url,
                );
            }
            None => {}
        }
    }

    // Border.
    let bw = style.border_width;
    if bw.iter().any(|w| *w > 0.0) {
        let uniform = bw[0] == bw[1] && bw[1] == bw[2] && bw[2] == bw[3];
        let colors_uniform = style.border_color.windows(2).all(|w| w[0] == w[1]);
        let _styles_uniform = style.border_style.windows(2).all(|w| w[0] == w[1]);
        if uniform && colors_uniform && bw[0] > 0.0 && style.border_style[0].paints() {
            let half = (bw[0] / 2.0) as f64;
            let inner = Rect::new(
                rect.x0 + half,
                rect.y0 + half,
                rect.x1 - half,
                rect.y1 - half,
            );
            let rr = RoundedRect::from_rect(inner, (radius - bw[0] / 2.0).max(0.0) as f64);
            scene.stroke(
                &kurbo::Stroke::new(bw[0] as f64),
                transform,
                style.border_color[0],
                None,
                &rr,
            );
        } else {
            for (i, seg) in edge_segments(rect, radius).iter().enumerate() {
                if bw[i] > 0.0 && style.border_style[i].paints() {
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

    // Outline (drawn outside the border box).
    if style.outline_width > 0.0 {
        let color = style.outline_color.unwrap_or(style.color);
        let off = style.outline_offset as f64 + style.outline_width as f64 / 2.0;
        let outer = Rect::new(rect.x0 - off, rect.y0 - off, rect.x1 + off, rect.y1 + off);
        scene.stroke(
            &kurbo::Stroke::new(style.outline_width as f64),
            transform,
            color,
            None,
            &outer,
        );
    }
}

/// Paint one `background-image: url(...)` layer with size/position/repeat.
#[allow(clippy::too_many_arguments)]
fn paint_bg_image(
    cx: &PaintCx,
    scene: &mut vello::Scene,
    _style: &ComputedStyle,
    geom: &BoxGeometry,
    radius: f32,
    transform: Affine,
    scroll: (f32, f32),
    layer: &crate::values::BackgroundLayer,
    url: &str,
) {
    let Some(img) = cx.images.get(url) else {
        return;
    };
    let iw = img.image.width as f32;
    let ih = img.image.height as f32;
    if iw <= 0.0 || ih <= 0.0 {
        return;
    }
    // Tile area: the padding box.
    let px = geom.x + scroll.0;
    let py = geom.y + scroll.1;
    let area_w = geom.w;
    let area_h = geom.h;
    if area_w <= 0.0 || area_h <= 0.0 {
        return;
    }

    // Resolve background-size.
    let (dw, dh) = match &layer.size {
        BgSize::Cover => {
            let s = (area_w / iw).max(area_h / ih);
            (iw * s, ih * s)
        }
        BgSize::Contain => {
            let s = (area_w / iw).min(area_h / ih);
            (iw * s, ih * s)
        }
        BgSize::Explicit(wd, hd) => {
            let resolve = |d: &BgDim, intrinsic: f32, basis: f32| match d {
                BgDim::Auto => intrinsic,
                BgDim::LenPct(l) => l.resolve(basis),
            };
            let w = resolve(wd, iw, area_w);
            let h = match hd {
                BgDim::Auto => {
                    if matches!(wd, BgDim::Auto) {
                        ih
                    } else {
                        w * ih / iw
                    }
                }
                BgDim::LenPct(l) => l.resolve(area_h),
            };
            (w, h)
        }
        BgSize::Auto => (iw, ih),
    };
    if dw <= 0.0 || dh <= 0.0 {
        return;
    }

    // Resolve background-position: x/y offsets.
    let pos_x = layer.position[0].resolve((area_w - dw).max(0.0));
    let pos_y = layer.position[1].resolve((area_h - dh).max(0.0));

    // Tile within the padding box, clipped by the rounded rect.
    let rr = RoundedRect::from_rect(
        Rect::new(
            px as f64,
            py as f64,
            (px + area_w) as f64,
            (py + area_h) as f64,
        ),
        (radius.max(0.0)) as f64,
    );
    scene.push_clip_layer(peniko::Fill::NonZero, transform, &rr);
    let nx = match layer.repeat {
        BgRepeat::NoRepeat | BgRepeat::RepeatY => 1,
        _ => (((area_w - pos_x) / dw).ceil().max(1.0) as usize).min(12),
    };
    let ny = match layer.repeat {
        BgRepeat::NoRepeat | BgRepeat::RepeatX => 1,
        _ => (((area_h - pos_y) / dh).ceil().max(1.0) as usize).min(12),
    };
    for iy in 0..ny {
        for ix in 0..nx {
            let x = pos_x + ix as f32 * dw;
            let y = pos_y + iy as f32 * dh;
            let t = transform
                * Affine::translate(((px + x) as f64, (py + y) as f64))
                * Affine::scale_non_uniform((dw / iw) as f64, (dh / ih) as f64);
            scene.draw_image(img, t);
        }
    }
    scene.pop_layer();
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
    let rr = RoundedRect::from_rect(rect, radius.max(0.0) as f64);
    let gradient = build_peniko_gradient(g, geom.w, geom.h);
    let t = transform * Affine::translate(((geom.x + scroll.0) as f64, (geom.y + scroll.1) as f64));
    scene.fill(peniko::Fill::NonZero, t, &gradient, None, &rr);
}

/// peniko gradient for a descriptor over a `w`×`h` box (local coordinates).
pub fn build_peniko_gradient(g: &GradientDesc, w: f32, h: f32) -> peniko::Gradient {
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
            let w = w as f64;
            let h = h as f64;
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
                start_center: kurbo::Point::new(w as f64 / 2.0, h as f64 / 2.0),
                start_radius: 0.0,
                end_center: kurbo::Point::new(w as f64 / 2.0, h as f64 / 2.0),
                end_radius: (w.max(h) / 2.0) as f32,
            })
        }
        GradientKind::Conic { angle } => {
            peniko::GradientKind::Sweep(peniko::SweepGradientPosition {
                center: kurbo::Point::new(w as f64 / 2.0, h as f64 / 2.0),
                start_angle: *angle,
                end_angle: *angle + std::f32::consts::TAU,
            })
        }
    };
    peniko::Gradient {
        kind,
        extend: peniko::Extend::Pad,
        interpolation_cs: g.interp,
        hue_direction: peniko::color::HueDirection::Shorter,
        interpolation_alpha_space: peniko::InterpolationAlphaSpace::Premultiplied,
        stops,
    }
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

/// Transform origin in the SAME space paint fills geometry in — absolute
/// layout px plus the box's scroll offset (element origin + the resolved
/// offset). The offset alone pivoted every scale/rotate around the document
/// origin: a hovered 22px checkbox at y=277 scaled toward (0,0) and jumped
/// ~21px down-left (the "checkbox placed wrong" bug), and any rotated
/// decoration wandered across the page.
fn transform_origin_px(
    style: &ComputedStyle,
    geom: &BoxGeometry,
    scroll: (f32, f32),
) -> (f32, f32) {
    (
        geom.x + scroll.0 + style.transform_origin[0].resolve(geom.w),
        geom.y + scroll.1 + style.transform_origin[1].resolve(geom.h),
    )
}

/// Bounding box of a rect mapped through an affine (hit rects are
/// screen-space axis-aligned boxes).
fn transform_rect_bbox(a: &Affine, r: Rect) -> Rect {
    let pts = [
        *a * kurbo::Point::new(r.x0, r.y0),
        *a * kurbo::Point::new(r.x1, r.y0),
        *a * kurbo::Point::new(r.x0, r.y1),
        *a * kurbo::Point::new(r.x1, r.y1),
    ];
    let mut min_x = f64::MAX;
    let mut min_y = f64::MAX;
    let mut max_x = f64::MIN;
    let mut max_y = f64::MIN;
    for p in pts {
        min_x = min_x.min(p.x);
        min_y = min_y.min(p.y);
        max_x = max_x.max(p.x);
        max_y = max_y.max(p.y);
    }
    Rect::new(min_x, min_y, max_x, max_y)
}

// ---------------------------------------------------------------------------
// Engine-drawn form controls
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn paint_form_control(
    cx: &PaintCx,
    scene: &mut vello::Scene,
    node: NodeId,
    style: &ComputedStyle,
    geom: &BoxGeometry,
    transform: Affine,
    scroll: (f32, f32),
) {
    let tag = cx.dom.node(node).tag();
    if tag != "input" && tag != "select" && tag != "progress" && tag != "textarea" {
        return;
    }
    let ty = cx
        .dom
        .node(node)
        .element()
        .and_then(|e| e.attr("type"))
        .unwrap_or(if tag == "input" { "text" } else { "" })
        .to_ascii_lowercase();
    let state = cx.states.get(&node);
    let checked = state.map(|s| s.checked).unwrap_or(false);
    let focused = cx.focus == Some(node);
    let accent = style
        .accent_color
        .unwrap_or(peniko::Color::from_rgba8(0x3b, 0x82, 0xf6, 0xff));
    let bx = (geom.x + scroll.0) as f64;
    let by = (geom.y + scroll.1) as f64;
    let w = geom.w as f64;
    let h = geom.h as f64;
    let control_layout = cx.layout.control_text.get(&node);

    match (tag, ty.as_str()) {
        ("input", "checkbox") => {
            if style.appearance_none {
                return; // fully author-styled
            }
            let r = RoundedRect::from_rect(
                Rect::new(bx + 1.0, by + 1.0, bx + w - 1.0, by + h - 1.0),
                3.0,
            );
            scene.fill(
                peniko::Fill::NonZero,
                transform,
                if checked {
                    accent
                } else {
                    peniko::Color::from_rgba8(255, 255, 255, 255)
                },
                None,
                &r,
            );
            scene.stroke(
                &kurbo::Stroke::new(1.0),
                transform,
                peniko::Color::from_rgba8(0x94, 0x94, 0x94, 0xff),
                None,
                &r,
            );
            if checked {
                let mut path = kurbo::BezPath::new();
                path.move_to((bx + w * 0.22, by + h * 0.52));
                path.line_to((bx + w * 0.42, by + h * 0.72));
                path.line_to((bx + w * 0.78, by + h * 0.3));
                scene.stroke(
                    &kurbo::Stroke::new((h * 0.14).max(1.5)),
                    transform,
                    peniko::Color::from_rgba8(255, 255, 255, 255),
                    None,
                    &path,
                );
            }
        }
        ("input", "radio") => {
            if style.appearance_none {
                return;
            }
            let cxp = bx + w / 2.0;
            let cyp = by + h / 2.0;
            let rr = (w.min(h) / 2.0 - 1.0).max(2.0);
            let ring = kurbo::Circle::new((cxp, cyp), rr);
            scene.fill(
                peniko::Fill::NonZero,
                transform,
                if checked {
                    accent
                } else {
                    peniko::Color::from_rgba8(255, 255, 255, 255)
                },
                None,
                &ring,
            );
            scene.stroke(
                &kurbo::Stroke::new(1.0),
                transform,
                peniko::Color::from_rgba8(0x94, 0x94, 0x94, 0xff),
                None,
                &ring,
            );
            if checked {
                let dot = kurbo::Circle::new((cxp, cyp), rr * 0.5);
                scene.fill(
                    peniko::Fill::NonZero,
                    transform,
                    peniko::Color::from_rgba8(255, 255, 255, 255),
                    None,
                    &dot,
                );
            }
        }
        ("input", "range") => {
            if style.appearance_none {
                return;
            }
            let min: f32 = attr_f32(cx, node, "min", 0.0);
            let max: f32 = attr_f32(cx, node, "max", 100.0);
            let val: f32 = cx
                .values
                .get(&node)
                .and_then(|v| v.parse::<f32>().ok())
                .unwrap_or(min);
            let frac = if max > min {
                ((val - min) / (max - min)).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let track_y = by + h / 2.0;
            let track = kurbo::Line::new((bx + 4.0, track_y), (bx + w - 4.0, track_y));
            scene.stroke(
                &kurbo::Stroke::new(4.0),
                transform,
                peniko::Color::from_rgba8(0xd4, 0xd4, 0xd8, 0xff),
                None,
                &track,
            );
            let fill_end = bx + 4.0 + (w - 8.0) * frac as f64;
            scene.stroke(
                &kurbo::Stroke::new(4.0),
                transform,
                accent,
                None,
                &kurbo::Line::new((bx + 4.0, track_y), (fill_end, track_y)),
            );
            let thumb = kurbo::Circle::new((fill_end, track_y), (h * 0.45).max(6.0));
            scene.fill(
                peniko::Fill::NonZero,
                transform,
                peniko::Color::from_rgba8(255, 255, 255, 255),
                None,
                &thumb,
            );
            scene.stroke(&kurbo::Stroke::new(1.0), transform, accent, None, &thumb);
        }
        ("progress", _) => {
            if style.appearance_none {
                return;
            }
            let max: f32 = attr_f32(cx, node, "max", 1.0);
            let val: f32 = cx
                .values
                .get(&node)
                .and_then(|v| v.parse::<f32>().ok())
                .unwrap_or(0.0);
            let frac = if max > 0.0 {
                (val / max).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let track =
                RoundedRect::from_rect(Rect::new(bx, by, bx + w, by + h), (h / 2.0).max(1.0));
            scene.fill(
                peniko::Fill::NonZero,
                transform,
                peniko::Color::from_rgba8(0xe4, 0xe4, 0xe7, 0xff),
                None,
                &track,
            );
            let fill = RoundedRect::from_rect(
                Rect::new(bx, by, bx + (w * frac as f64).max(1.0), by + h),
                (h / 2.0).max(1.0),
            );
            scene.fill(peniko::Fill::NonZero, transform, accent, None, &fill);
        }
        ("select", _) => {
            // Current value + chevron.
            if let Some(tlayout) = control_layout {
                let line_h = style.line_height_px();
                let mut para = crate::layout::ParagraphPaint {
                    owner: node,
                    layout: tlayout.clone(),
                    pos: (
                        geom.x + scroll.0 + style.padding[3].resolve(geom.w),
                        geom.y
                            + scroll.1
                            + style.padding[0].resolve(geom.w)
                            + ((h as f32
                                - style.padding[0].resolve(geom.w)
                                - style.padding[2].resolve(geom.w)
                                - line_h)
                                / 2.0)
                                .max(0.0),
                    ),
                    clamp: 1,
                    pseudo: None,
                };
                para.pos.1 = (para.pos.1).max(geom.y + scroll.1);
                draw_paragraph(scene, &para, transform, style, (0.0, 0.0));
            }
            // Chevron.
            let cxp = bx + w - 12.0;
            let cyp = by + h / 2.0;
            let mut ch = kurbo::BezPath::new();
            ch.move_to((cxp - 4.0, cyp - 2.0));
            ch.line_to((cxp, cyp + 2.0));
            ch.line_to((cxp + 4.0, cyp - 2.0));
            scene.stroke(
                &kurbo::Stroke::new(1.6),
                transform,
                peniko::Color::from_rgba8(0x52, 0x52, 0x5b, 0xff),
                None,
                &ch,
            );
        }
        _ => {
            // Text-like input / textarea: value text, caret, placeholder.
            let value = cx.values.get(&node).cloned().unwrap_or_default();
            let line_h = style.line_height_px();
            let text_y = geom.y
                + scroll.1
                + style.padding[0].resolve(geom.w)
                + ((h as f32
                    - style.padding[0].resolve(geom.w)
                    - style.padding[2].resolve(geom.w)
                    - line_h)
                    / 2.0)
                    .max(0.0);
            if let Some(tlayout) = control_layout {
                let mut para = crate::layout::ParagraphPaint {
                    owner: node,
                    layout: tlayout.clone(),
                    pos: (geom.x + scroll.0 + style.padding[3].resolve(geom.w), text_y),
                    clamp: if tag == "textarea" { 0 } else { 1 },
                    pseudo: None,
                };
                para.pos.1 = para.pos.1.max(geom.y + scroll.1);
                draw_paragraph(scene, &para, transform, style, (0.0, 0.0));
                // Caret at the end of the value while focused.
                if focused {
                    let caret_color = style.caret_color.unwrap_or(style.color).with_alpha(1.0);
                    let tw = if value.is_empty() {
                        0.0
                    } else {
                        tlayout.width()
                    };
                    let caret_h = line_h.max(style.font_size * 1.1);
                    let cxp = (bx + style.padding[3].resolve(geom.w) as f64 + tw as f64)
                        .min(bx + w - 2.0);
                    scene.stroke(
                        &kurbo::Stroke::new(1.4),
                        transform,
                        caret_color,
                        None,
                        &kurbo::Line::new(
                            (cxp, by + style.padding[0].resolve(geom.w) as f64 + 1.0),
                            (
                                cxp,
                                by + style.padding[0].resolve(geom.w) as f64 + 1.0 + caret_h as f64,
                            ),
                        ),
                    );
                    let _ = cx.now; // blink handled by repaint cadence
                }
            }
        }
    }
}

fn attr_f32(cx: &PaintCx, node: NodeId, name: &str, default: f32) -> f32 {
    cx.dom
        .node(node)
        .element()
        .and_then(|e| e.attr(name))
        .and_then(|v| v.trim().parse::<f32>().ok())
        .unwrap_or(default)
}

/// The select popup overlay (engine draws it after the main tree).
pub struct PopupState {
    pub select: NodeId,
    /// (option node, label, prebuilt text layout)
    pub options: Vec<(NodeId, String, crate::text::TextLayout)>,
    pub box_rect: Rect,
}

pub fn paint_popup(
    cx: &PaintCx,
    scene: &mut vello::Scene,
    popup: &PopupState,
    selected: Option<NodeId>,
    hit: &mut Vec<HitBox>,
) {
    // Panel.
    scene.fill(
        peniko::Fill::NonZero,
        Affine::IDENTITY,
        peniko::Color::from_rgba8(255, 255, 255, 255),
        None,
        &popup.box_rect,
    );
    scene.stroke(
        &kurbo::Stroke::new(1.0),
        Affine::IDENTITY,
        peniko::Color::from_rgba8(0xd4, 0xd4, 0xd8, 0xff),
        None,
        &popup.box_rect,
    );
    let row_h = 28.0;
    for (i, (node, _label, tlayout)) in popup.options.iter().enumerate() {
        let row = Rect::new(
            popup.box_rect.x0,
            popup.box_rect.y0 + (i as f64) * row_h,
            popup.box_rect.x1,
            popup.box_rect.y0 + ((i + 1) as f64) * row_h,
        );
        if Some(*node) == selected {
            scene.fill(
                peniko::Fill::NonZero,
                Affine::IDENTITY,
                peniko::Color::from_rgba8(0x3b, 0x82, 0xf6, 0x33),
                None,
                &row,
            );
        }
        let st = cx.styles.get(&popup.select).cloned().unwrap_or_default();
        let mut para = crate::layout::ParagraphPaint {
            owner: *node,
            layout: tlayout.clone(),
            pos: (
                (row.x0 + 8.0) as f32,
                (row.y0 + (row_h - (st.font_size * 1.2) as f64) / 2.0) as f32,
            ),
            clamp: 1,
            pseudo: None,
        };
        para.pos.1 = para.pos.1.max((row.y0 + 3.0) as f32);
        draw_paragraph(scene, &para, Affine::IDENTITY, &st, (0.0, 0.0));
        hit.push(HitBox {
            node: *node,
            rect: row,
        });
    }
}
