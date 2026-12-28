//! Layout: DOM → taffy tree (block/flex/grid), paragraphs measured via parley.
//!
//! Block-tree model: block-level children become taffy nodes; consecutive
//! inline-level children (text + inline elements) merge into one *paragraph*
//! leaf measured by parley (shaping, line breaking, bidi, alignment).
//! Inline-blocks inside paragraphs split paragraphs at v0.1 (documented gap).

use crate::dom::NodeId;
use crate::style::{ComputedStyle, Display as VDisplay, Position as VPosition};
use crate::text::{TextEngine, TextLayout};
use crate::values::{Length, LineHeight};
use std::collections::HashMap;
use taffy::geometry::Point;
use taffy::prelude::*;
use taffy::style::{GridTemplateRepetition, Overflow};
use taffy::tree::{Baselines, LayoutInput, LayoutOutput, RunMode, ScrollableOverflow};

pub type TaffyNodeId = taffy::NodeId;

/// Leaf context for the measure function.
#[derive(Debug, Clone)]
pub enum LeafMeta {
    /// Paragraph of inline content owned by `owner`, covering `run` nodes.
    Paragraph { owner: NodeId, run: Vec<NodeId> },
    /// Replaced element (image) with intrinsic size.
    Image {
        owner: NodeId,
        intrinsic: Option<(f32, f32)>,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct BoxGeometry {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// A laid-out paragraph, ready to paint.
pub struct ParagraphPaint {
    /// Owning element (for paint attribution + pseudo-elements).
    pub owner: NodeId,
    pub layout: TextLayout,
    /// Absolute position of the paragraph's box (px).
    pub pos: (f32, f32),
    /// Number of lines to render (line-clamp), 0 = all.
    pub clamp: u32,
}

pub struct LayoutResult {
    pub taffy: TaffyTree<LeafMeta>,
    pub node_map: HashMap<NodeId, TaffyNodeId>,
    pub geometry: HashMap<NodeId, BoxGeometry>,
    /// Paragraphs keyed by owning element.
    pub paragraphs: Vec<ParagraphPaint>,
    /// Content size for scrollable containers: (width, height).
    pub scroll_content: HashMap<NodeId, (f32, f32)>,
    /// Root content height (for root scrolling).
    pub root_content_height: f32,
}

pub struct LayoutInputCx<'a> {
    pub dom: &'a crate::dom::Dom,
    pub styles: &'a HashMap<NodeId, ComputedStyle>,
    pub text: &'a mut TextEngine,
    pub viewport_w: f32,
    pub viewport_h: f32,
    pub dpr_scale: f32,
    pub image_sizes: &'a HashMap<String, (f32, f32)>,
}

/// Compute layout for the document. Returns geometry in CSS px.
pub fn layout_document(cx: &mut LayoutInputCx) -> LayoutResult {
    let mut tree: TaffyTree<LeafMeta> = TaffyTree::new();
    let mut node_map: HashMap<NodeId, TaffyNodeId> = HashMap::new();

    let root_el = cx
        .dom
        .element_children(cx.dom.document)
        .next()
        .unwrap_or(cx.dom.document);
    let root_tn = build_subtree(cx, &mut tree, root_el, &mut node_map);

    let dom: &crate::dom::Dom = cx.dom;
    let styles: &HashMap<NodeId, ComputedStyle> = cx.styles;
    let text_engine: &mut TextEngine = cx.text;
    let scale = cx.dpr_scale;

    let measure = |input: LayoutInput,
                   _node: TaffyNodeId,
                   ctx: Option<&mut LeafMeta>,
                   _style: &Style|
     -> LayoutOutput {
        // ComputeSize is taffy's content-sizing pass (flex-basis/grid track
        // resolution) — it must measure too; only hidden layout skips.
        if input.run_mode == RunMode::PerformHiddenLayout {
            return LayoutOutput::HIDDEN;
        }
        let meta = match ctx {
            Some(m) => m,
            None => return LayoutOutput::HIDDEN,
        };
        match meta {
            LeafMeta::Paragraph { run, .. } => {
                let pieces = collect_inline_pieces(dom, run);
                let text = pieces_to_string(&pieces);
                if text.is_empty() {
                    return LayoutOutput::from_sizes_and_baselines(
                        Size {
                            width: 0.0,
                            height: 0.0,
                        },
                        ScrollableOverflow::ZERO,
                        Baselines::NONE,
                    );
                }
                let max_w = match input.available_space.width {
                    AvailableSpace::Definite(w) => Some(w),
                    AvailableSpace::MaxContent => None,
                    AvailableSpace::MinContent => Some(0.0),
                };
                let container_style = ComputedStyle::default(); // replaced below
                let _ = container_style;
                // The paragraph inherits the OWNER's style; find it via the
                // run's first node's ancestor chain — cheaper: pass owner via
                // meta (we do) — but we can't clone style here cheaply; we
                // accept a lookup:
                // (owner style lookup happens through `run` parent)
                let owner = first_parent_of_run(dom, run);
                let cs = styles.get(&owner).cloned().unwrap_or_default();
                let layout = text_engine.build_layout(&text, &cs, scale, max_w.map(|w| w / scale));
                let h = layout.height() / scale;
                let w = layout.width() / scale;
                let baseline = first_baseline(&layout).unwrap_or(h);
                LayoutOutput::from_sizes_and_baselines(
                    Size {
                        width: w,
                        height: h,
                    },
                    ScrollableOverflow::ZERO,
                    Baselines {
                        first: Some(baseline),
                        last: None,
                    },
                )
            }
            LeafMeta::Image { intrinsic, .. } => {
                let style_w = input.known_dimensions.width;
                let style_h = input.known_dimensions.height;
                let (iw, ih) = intrinsic.unwrap_or((0.0, 0.0));
                let w = style_w.unwrap_or(iw);
                let h = match (style_h, style_w) {
                    (Some(h), _) => h,
                    (None, Some(w)) => {
                        if iw > 0.0 {
                            w * ih / iw
                        } else {
                            ih
                        }
                    }
                    _ => ih,
                };
                LayoutOutput::from_sizes_and_baselines(
                    Size {
                        width: w,
                        height: h,
                    },
                    ScrollableOverflow::ZERO,
                    Baselines::NONE,
                )
            }
        }
    };

    tree.compute_layout_with_measure(
        root_tn,
        Size {
            width: AvailableSpace::Definite(cx.viewport_w),
            height: AvailableSpace::MaxContent,
        },
        measure,
    )
    .expect("layout");

    // Map results back.
    let mut geometry: HashMap<NodeId, BoxGeometry> = HashMap::new();
    let mut paragraphs: Vec<ParagraphPaint> = Vec::new();
    let mut scroll_content: HashMap<NodeId, (f32, f32)> = HashMap::new();
    let mut root_content_height = 0.0f32;

    let mut inv: HashMap<TaffyNodeId, NodeId> = HashMap::new();
    for (&dn, &tnn) in node_map.iter() {
        inv.insert(tnn, dn);
    }

    let mut stack: Vec<(NodeId, TaffyNodeId, f32, f32)> = vec![(root_el, root_tn, 0.0, 0.0)];
    while let Some((node, tn, abs_x, abs_y)) = stack.pop() {
        let layout = tree.layout(tn).expect("layout after compute");
        let border_box = BoxGeometry {
            x: abs_x + layout.location.x,
            y: abs_y + layout.location.y,
            w: layout.size.width,
            h: layout.size.height,
        };
        geometry.insert(node, border_box);
        let s = cx.styles.get(&node);
        let (pad_l, pad_t, bw_l, bw_t) = s
            .map(|st| {
                (
                    st.padding[3].resolve(border_box.w),
                    st.padding[0].resolve(border_box.w),
                    st.border_width[3],
                    st.border_width[0],
                )
            })
            .unwrap_or((0.0, 0.0, 0.0, 0.0));
        let _ = (pad_l, pad_t, bw_l, bw_t);

        let child_tns: Vec<TaffyNodeId> = tree.children(tn).unwrap_or_default();
        let mut child_abs: Vec<(NodeId, TaffyNodeId, f32, f32)> = Vec::new();
        for ctn in &child_tns {
            let cl = tree.layout(*ctn).expect("layout");
            let cx_ = border_box.x + cl.location.x;
            let cy_ = border_box.y + cl.location.y;
            // Text-leaf elements (and paragraph leaves of mixed containers)
            // build their final paint layout here.
            if let Some(LeafMeta::Paragraph { owner, run }) = tree.get_node_context(*ctn).cloned() {
                let avail_w = cl.size.width;
                let pieces = collect_inline_pieces(cx.dom, &run);
                let text = pieces_to_string(&pieces);
                let cs = cx.styles.get(&owner).cloned().unwrap_or_default();
                if !text.trim().is_empty() {
                    let tlayout = cx.text.build_layout(
                        &text,
                        &cs,
                        cx.dpr_scale,
                        Some(avail_w / cx.dpr_scale),
                    );
                    let clamp = cs.line_clamp;
                    // Text starts inside the element's padding.
                    let pad_l = cs.padding[3].resolve(cl.size.width);
                    let pad_t = cs.padding[0].resolve(cl.size.width);
                    paragraphs.push(ParagraphPaint {
                        owner,
                        layout: tlayout,
                        pos: (cx_ + pad_l, cy_ + pad_t),
                        clamp,
                    });
                }
                // Record geometry for the element itself (it may be a real
                // DOM element acting as its own text leaf).
                if let Some(&dn) = inv.get(ctn) {
                    geometry.insert(
                        dn,
                        BoxGeometry {
                            x: cx_,
                            y: cy_,
                            w: cl.size.width,
                            h: cl.size.height,
                        },
                    );
                }
                continue; // leaves have no children
            }
            if let Some(&dn) = inv.get(ctn) {
                child_abs.push((dn, *ctn, border_box.x, border_box.y));
            }
        }
        for c in child_abs {
            stack.push(c);
        }

        // Scrollable content size.
        let is_scrollable = s
            .map(|st| {
                matches!(
                    st.overflow_y,
                    crate::style::Overflow::Scroll | crate::style::Overflow::Auto
                )
            })
            .unwrap_or(false);
        if is_scrollable {
            let mut content_h = border_box.h;
            let mut content_w = border_box.w;
            for ctn in &child_tns {
                let cl = tree.layout(*ctn).expect("layout");
                content_h = content_h.max(cl.location.y + cl.size.height);
                content_w = content_w.max(cl.location.x + cl.size.width);
            }
            scroll_content.insert(node, (content_w, content_h));
        }
        if node == root_el {
            let mut ch = border_box.h;
            for ctn in &child_tns {
                let cl = tree.layout(*ctn).expect("layout");
                ch = ch.max(cl.location.y + cl.size.height);
            }
            root_content_height = ch;
        }
    }

    LayoutResult {
        taffy: tree,
        node_map,
        geometry,
        paragraphs,
        scroll_content,
        root_content_height,
    }
}

fn first_parent_of_run(dom: &crate::dom::Dom, run: &[NodeId]) -> NodeId {
    for &n in run {
        if let Some(p) = dom.parent(n) {
            return p;
        }
    }
    dom.document
}

fn first_baseline(layout: &TextLayout) -> Option<f32> {
    for line in layout.lines() {
        for item in line.items() {
            if let parley::PositionedLayoutItem::GlyphRun(g) = item {
                return Some(g.baseline());
            }
        }
    }
    None
}

fn build_subtree(
    cx: &mut LayoutInputCx,
    tree: &mut TaffyTree<LeafMeta>,
    node: NodeId,
    node_map: &mut HashMap<NodeId, TaffyNodeId>,
) -> TaffyNodeId {
    let style = cx.styles.get(&node).cloned().unwrap_or_default();
    let basis = (cx.viewport_w, cx.viewport_h);

    // Classify children.
    let mut taffy_children: Vec<TaffyNodeId> = Vec::new();
    let mut inline_run: Vec<NodeId> = Vec::new();
    for child in cx.dom.children(node).collect::<Vec<_>>() {
        let cdata = cx.dom.node(child);
        match &cdata.data {
            crate::dom::NodeData::Text(t) => {
                if !t.trim().is_empty() {
                    inline_run.push(child);
                }
            }
            crate::dom::NodeData::Element(_) => {
                let cs = cx.styles.get(&child).cloned().unwrap_or_default();
                match cs.display {
                    VDisplay::None | VDisplay::Contents => {}
                    VDisplay::Inline => inline_run.push(child),
                    _ => {
                        flush_inline_run(cx, tree, &mut inline_run, &mut taffy_children, node_map);
                        let tn = build_subtree(cx, tree, child, node_map);
                        taffy_children.push(tn);
                    }
                }
            }
            _ => {}
        }
    }
    // Capture the trailing inline run as a paragraph spec (not yet a node).
    let tail_run = if inline_run
        .iter()
        .any(|&n| cx.dom.node(n).is_text() || has_inline_text(cx.dom, n))
    {
        Some(std::mem::take(&mut inline_run))
    } else {
        None
    };

    let is_img = cx.dom.node(node).tag() == "img";
    if is_img {
        let src = cx
            .dom
            .node(node)
            .element()
            .and_then(|e| e.attr("src"))
            .unwrap_or("")
            .to_string();
        let intrinsic = cx.image_sizes.get(&src).copied();
        let tn = tree
            .new_leaf_with_context(
                to_taffy_style(&style, basis, false),
                LeafMeta::Image {
                    owner: node,
                    intrinsic,
                },
            )
            .expect("img leaf");
        node_map.insert(node, tn);
        return tn;
    }

    // A block element whose content is a single inline run IS the text leaf:
    // taffy then sizes it by measuring the paragraph directly (like real
    // engines), instead of wrapping an empty-sized container around a leaf.
    if taffy_children.is_empty() {
        if let Some(run) = tail_run {
            let tn = tree
                .new_leaf_with_context(
                    to_taffy_style(&style, basis, false),
                    LeafMeta::Paragraph { owner: node, run },
                )
                .expect("text leaf");
            node_map.insert(node, tn);
            return tn;
        }
        let tn = tree
            .new_leaf(to_taffy_style(&style, basis, false))
            .expect("leaf");
        node_map.insert(node, tn);
        return tn;
    }

    // Mixed content: block children + trailing inline run(s) → the trailing
    // run becomes a paragraph leaf child (v0.1 simplification).
    if let Some(run) = tail_run {
        let owner = node;
        let mut st = to_taffy_style(&style, basis, false);
        st.display = taffy::Display::Block;
        let tn = tree
            .new_leaf_with_context(st, LeafMeta::Paragraph { owner, run })
            .expect("paragraph leaf");
        taffy_children.push(tn);
    }

    let tn = tree
        .new_with_children(to_taffy_style(&style, basis, false), &taffy_children)
        .expect("container node");
    node_map.insert(node, tn);
    tn
}

fn flush_inline_run(
    cx: &mut LayoutInputCx,
    tree: &mut TaffyTree<LeafMeta>,
    run: &mut Vec<NodeId>,
    out: &mut Vec<TaffyNodeId>,
    node_map: &mut HashMap<NodeId, TaffyNodeId>,
) {
    if run.is_empty() {
        return;
    }
    let has_text = run
        .iter()
        .any(|&n| cx.dom.node(n).is_text() || has_inline_text(cx.dom, n));
    if !has_text {
        run.clear();
        return;
    }
    let owner = cx.dom.parent(run[0]).unwrap_or(cx.dom.document);
    let style = cx.styles.get(&owner).cloned().unwrap_or_default();
    let mut st = to_taffy_style(&style, (cx.viewport_w, cx.viewport_h), false);
    st.display = taffy::Display::Block;
    let run_taken = std::mem::take(run);
    let tn = tree
        .new_leaf_with_context(
            st,
            LeafMeta::Paragraph {
                owner,
                run: run_taken,
            },
        )
        .expect("paragraph leaf");
    // Paragraph leaves are NOT element nodes: they stay out of node_map so the
    // result walk treats them via their leaf context (paragraph building).
    out.push(tn);
}

fn has_inline_text(dom: &crate::dom::Dom, n: NodeId) -> bool {
    for c in dom.children(n) {
        let d = dom.node(c);
        if d.is_text() && d.text().map(|t| !t.trim().is_empty()).unwrap_or(false) {
            return true;
        }
        if d.is_element() && has_inline_text(dom, c) {
            return true;
        }
    }
    false
}

/// Inline content pieces for a paragraph.
pub enum InlinePiece {
    Text { text: String, style_node: NodeId },
}

pub fn collect_inline_pieces(dom: &crate::dom::Dom, run: &[NodeId]) -> Vec<InlinePiece> {
    let mut out = Vec::new();
    fn visit(dom: &crate::dom::Dom, n: NodeId, out: &mut Vec<InlinePiece>) {
        let d = dom.node(n);
        match &d.data {
            crate::dom::NodeData::Text(t) => {
                let text = collapse_ws(t);
                if !text.is_empty() {
                    out.push(InlinePiece::Text {
                        text,
                        style_node: n,
                    });
                }
            }
            crate::dom::NodeData::Element(_) => {
                for c in dom.children(n) {
                    visit(dom, c, out);
                }
            }
            _ => {}
        }
    }
    for &n in run {
        visit(dom, n, &mut out);
    }
    // Merge adjacent pieces with identical style nodes.
    let mut merged: Vec<InlinePiece> = Vec::new();
    for piece in out {
        let can_merge = match (&merged.last(), &piece) {
            (
                Some(InlinePiece::Text { style_node: ps, .. }),
                InlinePiece::Text { style_node, .. },
            ) => ps == style_node,
            _ => false,
        };
        if can_merge {
            if let (Some(InlinePiece::Text { text: prev, .. }), InlinePiece::Text { text, .. }) =
                (merged.last_mut(), &piece)
            {
                prev.push_str(text);
                continue;
            }
        }
        merged.push(piece);
    }
    if let Some(InlinePiece::Text { text, .. }) = merged.first_mut() {
        *text = text.trim_start_matches(' ').to_string();
    }
    merged
}

pub fn collapse_ws(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    let mut last_ws = false;
    for c in t.chars() {
        if c.is_whitespace() {
            if !last_ws {
                out.push(' ');
            }
            last_ws = true;
        } else {
            out.push(c);
            last_ws = false;
        }
    }
    out
}

fn pieces_to_string(pieces: &[InlinePiece]) -> String {
    let mut s = String::new();
    for p in pieces {
        if let InlinePiece::Text { text, .. } = p {
            if !s.is_empty() && !s.ends_with(' ') && !text.starts_with(' ') {
                s.push(' ');
            }
            s.push_str(text);
        }
    }
    s
}

// ---------------------------------------------------------------------------
// Taffy style conversion
// ---------------------------------------------------------------------------

fn dim_of(l: &Length) -> Dimension {
    match l {
        Length::Px(v) => Dimension::length(*v),
        Length::Pct(p) => Dimension::percent(*p),
        Length::Auto => Dimension::auto(),
    }
}

fn lpa(l: &Length) -> LengthPercentageAuto {
    match l {
        Length::Px(v) => LengthPercentageAuto::length(*v),
        Length::Pct(p) => LengthPercentageAuto::percent(*p),
        Length::Auto => LengthPercentageAuto::auto(),
    }
}

fn lp(v: &crate::values::LenPct) -> LengthPercentage {
    match v {
        crate::values::LenPct::Px(v) => LengthPercentage::length(*v),
        crate::values::LenPct::Pct(p) => LengthPercentage::percent(*p),
    }
}

fn align_of(a: &crate::style::AlignKeyword, stretch: bool) -> AlignItems {
    use crate::style::AlignKeyword as A;
    match a {
        A::Start => AlignItems::START,
        A::End => AlignItems::END,
        A::Center => AlignItems::CENTER,
        A::Stretch if stretch => AlignItems::STRETCH,
        A::Stretch => AlignItems::START,
        A::Baseline => AlignItems::BASELINE,
        A::SpaceBetween | A::SpaceAround | A::SpaceEvenly => AlignItems::START,
    }
}

fn align_content_of(a: &crate::style::AlignKeyword) -> AlignContent {
    use crate::style::AlignKeyword as A;
    match a {
        A::Start => AlignContent::START,
        A::End => AlignContent::END,
        A::Center => AlignContent::CENTER,
        A::Stretch => AlignContent::STRETCH,
        A::Baseline => AlignContent::START,
        A::SpaceBetween => AlignContent::SPACE_BETWEEN,
        A::SpaceAround => AlignContent::SPACE_AROUND,
        A::SpaceEvenly => AlignContent::SPACE_EVENLY,
    }
}

fn justify_of(a: &crate::style::AlignKeyword) -> JustifyContent {
    align_content_of(a)
}

pub fn to_taffy_style(s: &ComputedStyle, _basis: (f32, f32), is_root: bool) -> Style {
    let display = match s.display {
        VDisplay::None => Display::None,
        VDisplay::Flex | VDisplay::InlineFlex => Display::Flex,
        VDisplay::Grid | VDisplay::InlineGrid => Display::Grid,
        _ => Display::Block,
    };
    let position = match s.position {
        VPosition::Absolute | VPosition::Fixed => Position::Absolute,
        VPosition::Relative | VPosition::Sticky => Position::Relative,
        VPosition::Static => Position::Static,
    };
    let mut st = Style::default();
    st.display = display;
    st.position = position;
    st.size = Size {
        width: dim_of(&s.width),
        height: dim_of(&s.height),
    };
    st.min_size = Size {
        width: lpa(&s.min_width),
        height: lpa(&s.min_height),
    };
    st.max_size = Size {
        width: lpa(&s.max_width),
        height: lpa(&s.max_height),
    };
    st.aspect_ratio = s.aspect_ratio;
    st.margin = Rect {
        top: lpa(&s.margin[0]),
        right: lpa(&s.margin[1]),
        bottom: lpa(&s.margin[2]),
        left: lpa(&s.margin[3]),
    };
    st.padding = Rect {
        top: lp(&s.padding[0]),
        right: lp(&s.padding[1]),
        bottom: lp(&s.padding[2]),
        left: lp(&s.padding[3]),
    };
    st.border = Rect {
        top: LengthPercentage::length(s.border_width[0]),
        right: LengthPercentage::length(s.border_width[1]),
        bottom: LengthPercentage::length(s.border_width[2]),
        left: LengthPercentage::length(s.border_width[3]),
    };
    st.inset = Rect {
        top: lpa(&s.inset[0]),
        right: lpa(&s.inset[1]),
        bottom: lpa(&s.inset[2]),
        left: lpa(&s.inset[3]),
    };
    if display == Display::Flex {
        st.flex_direction = match s.flex_direction {
            crate::style::FlexDirection::Row => FlexDirection::Row,
            crate::style::FlexDirection::RowReverse => FlexDirection::RowReverse,
            crate::style::FlexDirection::Column => FlexDirection::Column,
            crate::style::FlexDirection::ColumnReverse => FlexDirection::ColumnReverse,
        };
        st.flex_wrap = match s.flex_wrap {
            crate::style::FlexWrap::NoWrap => FlexWrap::NoWrap,
            crate::style::FlexWrap::Wrap => FlexWrap::Wrap,
            crate::style::FlexWrap::WrapReverse => FlexWrap::WrapReverse,
        };
        st.flex_grow = s.flex_grow;
        st.flex_shrink = s.flex_shrink;
        st.flex_basis = dim_of(&s.flex_basis);
        st.justify_content = justify_of(&s.justify_content);
        st.align_items = align_of(&s.align_items, true);
        st.align_content = align_content_of(&s.align_content);
        st.gap = Size {
            width: lp(&to_lp(&s.column_gap)),
            height: lp(&to_lp(&s.row_gap)),
        };
    }
    if display == Display::Grid {
        st.justify_content = justify_of(&s.justify_content);
        st.align_items = align_of(&s.align_items, true);
        st.align_content = align_content_of(&s.align_content);
        st.gap = Size {
            width: lp(&to_lp(&s.column_gap)),
            height: lp(&to_lp(&s.row_gap)),
        };
        st.grid_auto_flow = if s.grid_auto_flow_row {
            GridAutoFlow::Row
        } else {
            GridAutoFlow::Column
        };
        if let Some(t) = &s.grid_template_columns {
            st.grid_template_columns = tracks_to_taffy(&t.tracks);
        }
        if let Some(t) = &s.grid_template_rows {
            st.grid_template_rows = tracks_to_taffy(&t.tracks);
        }
    }
    if is_root {
        st.overflow = Point {
            x: Overflow::Scroll,
            y: Overflow::Scroll,
        };
    } else {
        st.overflow = Point {
            x: overflow_of(s.overflow_x),
            y: overflow_of(s.overflow_y),
        };
    }
    st
}

fn to_lp(l: &Length) -> crate::values::LenPct {
    match l {
        Length::Px(v) => crate::values::LenPct::Px(*v),
        Length::Pct(p) => crate::values::LenPct::Pct(*p),
        Length::Auto => crate::values::LenPct::Px(0.0),
    }
}

fn overflow_of(o: crate::style::Overflow) -> Overflow {
    match o {
        crate::style::Overflow::Visible => Overflow::Visible,
        crate::style::Overflow::Hidden => Overflow::Hidden,
        crate::style::Overflow::Scroll | crate::style::Overflow::Auto => Overflow::Scroll,
    }
}

type TaffyTracks = Vec<taffy::style::GridTemplateComponent<String>>;

fn tracks_to_taffy(tracks: &[crate::decl::Track]) -> TaffyTracks {
    use crate::decl::{RepeatCount, Track as T};
    use taffy::style_helpers;
    tracks
        .iter()
        .map(|t| match t {
            T::Px(v) => GridTemplateComponent::Single(style_helpers::length(*v)),
            T::Pct(p) => GridTemplateComponent::Single(style_helpers::percent(*p)),
            T::Fr(f) => GridTemplateComponent::Single(style_helpers::fr(*f)),
            T::Auto => GridTemplateComponent::Single(track_pair(t)),
            T::MinContent => GridTemplateComponent::Single(style_helpers::min_content()),
            T::MaxContent => GridTemplateComponent::Single(style_helpers::max_content()),
            T::Minmax(lo, hi) => {
                GridTemplateComponent::Single(style_helpers::minmax(min_fn(lo), max_fn(hi)))
            }
            T::Repeat { count, tracks } => {
                let rc = match count {
                    RepeatCount::N(n) => taffy::style::RepetitionCount::Count(*n as u16),
                    RepeatCount::AutoFill => taffy::style::RepetitionCount::AutoFill,
                    RepeatCount::AutoFit => taffy::style::RepetitionCount::AutoFit,
                };
                let inner: Vec<TrackSizingFunction> =
                    tracks.iter().map(|t| track_pair(t)).collect();
                GridTemplateComponent::Repeat(taffy::style::GridTemplateRepetition {
                    count: rc,
                    tracks: inner,
                    line_names: Vec::new(),
                })
            }
        })
        .collect()
}

fn min_fn(t: &crate::decl::Track) -> taffy::style::MinTrackSizingFunction {
    use crate::decl::Track as T;
    use taffy::style_helpers;
    match t {
        T::Px(v) => style_helpers::length(*v),
        T::Pct(p) => style_helpers::percent(*p),
        T::Fr(_) | T::Repeat { .. } => taffy::style::MinTrackSizingFunction::AUTO,
        T::Auto => taffy::style::MinTrackSizingFunction::AUTO,
        T::MinContent => taffy::style::MinTrackSizingFunction::MIN_CONTENT,
        T::MaxContent => taffy::style::MinTrackSizingFunction::MAX_CONTENT,
        T::Minmax(lo, _) => min_fn(lo),
    }
}

fn max_fn(t: &crate::decl::Track) -> taffy::style::MaxTrackSizingFunction {
    use crate::decl::Track as T;
    use taffy::style_helpers;
    match t {
        T::Px(v) => style_helpers::length(*v),
        T::Pct(p) => style_helpers::percent(*p),
        T::Fr(f) => style_helpers::fr(*f),
        T::Auto | T::Repeat { .. } => taffy::style::MaxTrackSizingFunction::AUTO,
        T::MinContent => taffy::style::MaxTrackSizingFunction::MIN_CONTENT,
        T::MaxContent => taffy::style::MaxTrackSizingFunction::MAX_CONTENT,
        T::Minmax(_, hi) => max_fn(hi),
    }
}

fn track_pair(t: &crate::decl::Track) -> TrackSizingFunction {
    TrackSizingFunction {
        min: min_fn(t),
        max: max_fn(t),
    }
}
