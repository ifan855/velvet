//! Layout: DOM → taffy tree (block/flex/grid), paragraphs measured via parley.
//!
//! Block-tree model: block-level children become taffy nodes; consecutive
//! inline-level children (text + inline elements) merge into one *paragraph*
//! leaf measured by parley (shaping, line breaking, bidi, alignment).
//! Inline-blocks inside paragraphs split paragraphs at v0.1 (documented gap).

use crate::dom::NodeId;
use crate::style::{
    ComputedStyle, Display as VDisplay, Position as VPosition, WhiteSpace as VWhiteSpace,
};
use crate::text::{TextEngine, TextLayout};
use crate::values::Length;
use std::collections::{HashMap, HashSet};
use taffy::geometry::Point;
use taffy::prelude::*;
use taffy::style::Overflow;
use taffy::tree::{Baselines, LayoutInput, LayoutOutput, RunMode, ScrollableOverflow};

pub type TaffyNodeId = taffy::NodeId;

/// Leaf context for the measure function.
#[derive(Debug, Clone)]
pub enum LeafMeta {
    /// Paragraph of inline content owned by `owner`, covering `run` nodes.
    /// `pre`/`post` carry the owner's ::before/::after text (content that
    /// participates in the same inline flow, per css-content-3).
    Paragraph {
        owner: NodeId,
        run: Vec<NodeId>,
        pre: Option<(String, ComputedStyle)>,
        post: Option<(String, ComputedStyle)>,
    },
    /// Standalone ::before/::after box with its own text (owner has no inline
    /// run of its own — the pseudo content IS the content).
    PseudoText {
        owner: NodeId,
        pseudo: crate::css::Pseudo,
        content: String,
    },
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
    /// `Some` when this paragraph is a ::before/::after text of the owner.
    pub pseudo: Option<crate::css::Pseudo>,
}

pub struct LayoutResult {
    pub taffy: TaffyTree<LeafMeta>,
    pub node_map: HashMap<NodeId, TaffyNodeId>,
    pub geometry: HashMap<NodeId, BoxGeometry>,
    /// ::before/::after box geometry, keyed by (owner, pseudo).
    pub pseudo_geometry: HashMap<(NodeId, crate::css::Pseudo), BoxGeometry>,
    /// Paragraphs keyed by owning element.
    pub paragraphs: Vec<ParagraphPaint>,
    /// Content size for scrollable containers: (width, height).
    pub scroll_content: HashMap<NodeId, (f32, f32)>,
    /// Root content height (for root scrolling).
    pub root_content_height: f32,
    /// Root content width (for horizontal page scrolling).
    pub root_content_width: f32,
    /// Prebuilt text layouts for form-control values/placeholders/selects.
    pub control_text: HashMap<NodeId, TextLayout>,
}

pub struct LayoutInputCx<'a> {
    pub dom: &'a crate::dom::Dom,
    pub styles: &'a HashMap<NodeId, ComputedStyle>,
    /// Computed ::before/::after/::placeholder styles per element.
    pub pseudo_styles: &'a HashMap<(NodeId, crate::css::Pseudo), ComputedStyle>,
    pub text: &'a mut TextEngine,
    pub viewport_w: f32,
    pub viewport_h: f32,
    pub image_sizes: &'a HashMap<String, (f32, f32)>,
    /// Open `<details>` elements (non-summary children are skipped when closed).
    pub details_open: &'a HashSet<NodeId>,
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
    let root_tn = build_subtree(cx, &mut tree, root_el, &mut node_map, None);

    let dom: &crate::dom::Dom = cx.dom;
    let styles: &HashMap<NodeId, ComputedStyle> = cx.styles;
    let pseudo_styles: &HashMap<(NodeId, crate::css::Pseudo), ComputedStyle> = cx.pseudo_styles;
    let text_engine: &mut TextEngine = cx.text;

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
        // Owned clone: match arms bind by value (pseudo metadata is small).
        let meta = ctx.cloned();
        match meta {
            // No leaf context = an empty box (thumb, swatch, dot...). It is
            // NOT hidden: style-derived definite sizes still apply (percent
            // width, aspect-ratio, explicit dimensions). Returning
            // `LayoutOutput::HIDDEN` here collapsed every empty element to
            // 0x0.
            None => {
                return LayoutOutput::from_sizes_and_baselines(
                    Size {
                        width: input.known_dimensions.width.unwrap_or(0.0),
                        height: input.known_dimensions.height.unwrap_or(0.0),
                    },
                    ScrollableOverflow::ZERO,
                    Baselines::NONE,
                )
            }
            Some(meta) => match meta {
                LeafMeta::Paragraph {
                    owner,
                    run,
                    pre,
                    post,
                } => {
                    let owner = if run.is_empty() {
                        owner
                    } else {
                        first_parent_of_run(dom, &run)
                    };
                    let cs = styles.get(&owner).cloned().unwrap_or_default();
                    let pieces =
                        pieces_with_pseudo(dom, &run, cs.white_space, pre.as_ref(), post.as_ref());
                    let (_, runs) = pieces_to_runs(&pieces, styles);
                    if runs.is_empty() {
                        return LayoutOutput::from_sizes_and_baselines(
                            Size {
                                width: 0.0,
                                height: 0.0,
                            },
                            ScrollableOverflow::ZERO,
                            Baselines::NONE,
                        );
                    }
                    // Wrap at the box's known width when taffy provides one (its
                    // contract for text measures — the box WILL be that wide, and
                    // the height we return must match text wrapped inside it).
                    // Otherwise fall back to the available space: definite wraps,
                    // MaxContent measures the unwrapped line, MinContent asks for
                    // the smallest-word width (wrap at 0 = one word per line).
                    let max_w = match input.known_dimensions.width {
                        Some(kw) => Some(kw),
                        None => match input.available_space.width {
                            AvailableSpace::Definite(w) => Some(w),
                            AvailableSpace::MaxContent => None,
                            AvailableSpace::MinContent => Some(0.0),
                        },
                    };
                    // Text is measured at scale 1.0: taffy space, the scene and
                    // the text layouts all share CSS px units (the backend scales
                    // the scene by the device DPR at render time). The wrap
                    // constraint `max_w` is passed through in the same units.
                    let layout = text_engine.build_layout_runs(&cs, &runs, 1.0, max_w);
                    let mut h = layout.height();
                    let w = layout.width();
                    // line-clamp caps the BOX height too (paint truncates lines).
                    if cs.line_clamp > 0 {
                        let line_h = cs.line_height_px().max(1.0);
                        h = h.min(line_h * cs.line_clamp as f32);
                    }
                    let baseline = first_baseline(&layout).unwrap_or(h);
                    // Style-derived definite sizes (explicit width/height) win
                    // over the content-measured size — taffy hands them to the
                    // measure function and otherwise uses whatever we return.
                    // Content sizes are ceiled so taffy's integer rounding can
                    // never shrink a box below the text that has to fit in it
                    // (a floored width re-wrapped one-line headings mid-word).
                    LayoutOutput::from_sizes_and_baselines(
                        Size {
                            width: input.known_dimensions.width.unwrap_or(w.ceil()),
                            height: input.known_dimensions.height.unwrap_or(h.ceil()),
                        },
                        // Scrollable overflow must include text wider/taller than
                        // the box (pre/nowrap runs, long unbreakable words) —
                        // otherwise horizontal overflow is invisible to scroll
                        // containers and gets cut off with no way to reach it.
                        ScrollableOverflow::new(
                            Rect {
                                left: 0.0,
                                top: 0.0,
                                right: w.ceil().max(input.known_dimensions.width.unwrap_or(0.0)),
                                bottom: h.ceil().max(input.known_dimensions.height.unwrap_or(0.0)),
                            },
                            taffy::geometry::Point { x: false, y: false },
                        ),
                        Baselines {
                            first: Some(baseline),
                            last: None,
                        },
                    )
                }
                LeafMeta::PseudoText {
                    owner,
                    pseudo,
                    content,
                } => {
                    let cs = pseudo_styles
                        .get(&(owner, pseudo))
                        .cloned()
                        .unwrap_or_default();
                    let runs = if content.is_empty() {
                        Vec::new()
                    } else {
                        let pieces = vec![InlinePiece::Styled {
                            text: content,
                            style: cs.clone(),
                        }];
                        pieces_to_runs(&pieces, styles).1
                    };
                    if runs.is_empty() {
                        return LayoutOutput::from_sizes_and_baselines(
                            Size {
                                width: input.known_dimensions.width.unwrap_or(0.0),
                                height: input.known_dimensions.height.unwrap_or(0.0),
                            },
                            ScrollableOverflow::ZERO,
                            Baselines::NONE,
                        );
                    }
                    let max_w = match input.known_dimensions.width {
                        Some(kw) => Some(kw),
                        None => match input.available_space.width {
                            AvailableSpace::Definite(w) => Some(w),
                            AvailableSpace::MaxContent => None,
                            AvailableSpace::MinContent => Some(0.0),
                        },
                    };
                    let layout = text_engine.build_layout_runs(&cs, &runs, 1.0, max_w);
                    let h = layout.height();
                    let w = layout.width();
                    LayoutOutput::from_sizes_and_baselines(
                        Size {
                            width: input.known_dimensions.width.unwrap_or(w.ceil()),
                            height: input.known_dimensions.height.unwrap_or(h.ceil()),
                        },
                        ScrollableOverflow::new(
                            Rect {
                                left: 0.0,
                                top: 0.0,
                                right: w.ceil().max(input.known_dimensions.width.unwrap_or(0.0)),
                                bottom: h.ceil().max(input.known_dimensions.height.unwrap_or(0.0)),
                            },
                            taffy::geometry::Point { x: false, y: false },
                        ),
                        Baselines::NONE,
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
            },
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
    let mut pseudo_geometry: HashMap<(NodeId, crate::css::Pseudo), BoxGeometry> = HashMap::new();
    let mut paragraphs: Vec<ParagraphPaint> = Vec::new();
    let mut scroll_content: HashMap<NodeId, (f32, f32)> = HashMap::new();
    let mut root_content_height = 0.0f32;
    let mut root_content_width = 0.0f32;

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
            // ::before/::after boxes: record geometry (paint draws their
            // visuals) and lay out their text when non-empty.
            if let Some(LeafMeta::PseudoText {
                owner,
                pseudo,
                content,
            }) = tree.get_node_context(*ctn).cloned()
            {
                let mut gx = cx_;
                let mut gy = cy_;
                if content.trim().is_empty() {
                    if let Some(pstyle) = cx.pseudo_styles.get(&(owner, pseudo)) {
                        if matches!(
                            pstyle.display,
                            crate::style::Display::Inline | crate::style::Display::InlineBlock
                        ) {
                            // Inline pseudo box: sit on the owner's LAST text
                            // line, bottom edge on the baseline (taffy took it
                            // out of flow — see the ChildSpec::Pseudo arm).
                            if let Some(para) = paragraphs
                                .iter()
                                .rev()
                                .find(|p| p.owner == owner && p.pseudo.is_none())
                            {
                                if let Some(line) = para.layout.lines().last() {
                                    let m = line.metrics();
                                    let ml = pstyle.margin[3].resolve(cl.size.width);
                                    gx = para.pos.0 + m.offset + m.advance + ml.unwrap_or(0.0);
                                    gy = para.pos.1 + m.baseline - cl.size.height;
                                }
                            }
                        }
                    }
                }
                pseudo_geometry.insert(
                    (owner, pseudo),
                    BoxGeometry {
                        x: gx,
                        y: gy,
                        w: cl.size.width,
                        h: cl.size.height,
                    },
                );
                if !content.trim().is_empty() {
                    let cs = cx
                        .pseudo_styles
                        .get(&(owner, pseudo))
                        .cloned()
                        .unwrap_or_default();
                    let max_adv = cl.size.width.max(0.0);
                    let tlayout = cx.text.build_layout(&content, &cs, 1.0, Some(max_adv));
                    paragraphs.push(ParagraphPaint {
                        owner,
                        layout: tlayout,
                        pos: (cx_, cy_),
                        clamp: 0,
                        pseudo: Some(pseudo),
                    });
                }
                continue; // leaves have no children
            }
            // Text-leaf elements (and paragraph leaves of mixed containers)
            // build their final paint layout here.
            if let Some(LeafMeta::Paragraph {
                owner,
                run,
                pre,
                post,
            }) = tree.get_node_context(*ctn).cloned()
            {
                let avail_w = cl.size.width;
                let cs = cx.styles.get(&owner).cloned().unwrap_or_default();
                let pieces =
                    pieces_with_pseudo(cx.dom, &run, cs.white_space, pre.as_ref(), post.as_ref());
                let (_, runs) = pieces_to_runs(&pieces, cx.styles);
                if !runs.is_empty() {
                    // `avail_w` and the wrap constraint are both in CSS px:
                    // text layouts are built at scale 1.0 (scene units are CSS
                    // px; the backend scales the scene by the device DPR at
                    // render time), so the measured width must not be divided
                    // by the DPR here — doing so shrank every text leaf by the
                    // DPR factor (with a feedback loop across measure passes),
                    // wrapping text far too early and overlapping the page.
                    let max_adv = avail_w.max(0.0);
                    let single_line = matches!(
                        cs.white_space,
                        crate::style::WhiteSpace::Nowrap | crate::style::WhiteSpace::Pre
                    );
                    let tlayout = if cs.text_overflow_ellipsis && single_line {
                        cx.text.build_layout_runs_ellipsis(&cs, &runs, 1.0, max_adv)
                    } else {
                        cx.text.build_layout_runs(&cs, &runs, 1.0, Some(max_adv))
                    };
                    let clamp = cs.line_clamp;
                    paragraphs.push(ParagraphPaint {
                        owner,
                        layout: tlayout,
                        // Paragraph leaves own no padding of their own (see the
                        // leaf style in `build_subtree`): the owning
                        // container's padding is already reflected in the
                        // leaf's laid-out location.
                        pos: (cx_, cy_),
                        clamp,
                        pseudo: None,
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

        // Scrollable content size: taffy's scrollable overflow rect (includes
        // overflowing text and out-of-flow children), floored at the box size.
        let is_scrollable = s
            .map(|st| {
                matches!(
                    st.overflow_x,
                    crate::style::Overflow::Scroll | crate::style::Overflow::Auto
                ) || matches!(
                    st.overflow_y,
                    crate::style::Overflow::Scroll | crate::style::Overflow::Auto
                )
            })
            .unwrap_or(false);
        if is_scrollable {
            let overflow = tree
                .layout(tn)
                .expect("layout")
                .scrollable_overflow_rect
                .rect();
            let content_h = overflow.bottom.max(border_box.h);
            let content_w = overflow.right.max(border_box.w);
            scroll_content.insert(node, (content_w, content_h));
        }
        if node == root_el {
            let overflow = tree
                .layout(tn)
                .expect("layout")
                .scrollable_overflow_rect
                .rect();
            root_content_height = overflow.bottom.max(border_box.h);
            root_content_width = overflow.right.max(border_box.w);
        }
    }

    LayoutResult {
        taffy: tree,
        node_map,
        geometry,
        pseudo_geometry,
        paragraphs,
        scroll_content,
        root_content_height,
        root_content_width,
        control_text: HashMap::new(),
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

/// One classified child of a block container.
enum ChildSpec {
    /// Block-level element (recursive subtree) with its own style.
    Block(NodeId, ComputedStyle),
    /// Inline run (text + inline elements) → one paragraph leaf. `pre`/`post`
    /// carry the owner's ::before/::after text (inline pseudo content).
    Paragraph {
        run: Vec<NodeId>,
        style: ComputedStyle,
        pre: Option<(String, ComputedStyle)>,
        post: Option<(String, ComputedStyle)>,
    },
    /// ::before/::after BOX (content "" or standalone text leaf).
    Pseudo {
        owner: NodeId,
        pseudo: crate::css::Pseudo,
        style: ComputedStyle,
        /// Non-empty pseudo text rendered inside the box (its own leaf).
        text: Option<String>,
    },
    /// Image leaf.
    Image(NodeId, ComputedStyle),
}

impl ChildSpec {
    fn order(&self) -> i32 {
        match self {
            ChildSpec::Block(_, s) | ChildSpec::Image(_, s) => s.order,
            ChildSpec::Paragraph { style: s, .. } => s.order,
            ChildSpec::Pseudo { style: s, .. } => s.order,
        }
    }
    fn is_blockish(&self) -> bool {
        matches!(
            self,
            ChildSpec::Block(..) | ChildSpec::Image(..) | ChildSpec::Pseudo { .. }
        )
    }
    fn margin_top(&self) -> Length {
        match self {
            ChildSpec::Block(_, s) | ChildSpec::Image(_, s) => s.margin[0],
            ChildSpec::Paragraph { .. } => Length::Px(0.0),
            ChildSpec::Pseudo { style: s, .. } => s.margin[0],
        }
    }
    fn margin_bottom(&self) -> Length {
        match self {
            ChildSpec::Block(_, s) | ChildSpec::Image(_, s) => s.margin[2],
            ChildSpec::Paragraph { .. } => Length::Px(0.0),
            ChildSpec::Pseudo { style: s, .. } => s.margin[2],
        }
    }
    fn set_margin_top(&mut self, v: Length) {
        if let ChildSpec::Block(_, s) | ChildSpec::Image(_, s) = self {
            s.margin[0] = v;
        }
    }
    fn set_margin_bottom(&mut self, v: Length) {
        if let ChildSpec::Block(_, s) | ChildSpec::Image(_, s) = self {
            s.margin[2] = v;
        }
    }
}

/// Collapse adjacent vertical margins of block-level children (CSS margin
/// collapsing for in-flow block siblings). Percentages resolve against the
/// viewport width (containing block width is unknown pre-layout).
fn collapse_sibling_margins(specs: &mut [ChildSpec], viewport_w: f32) {
    let resolve = |l: &Length| l.resolve(viewport_w).unwrap_or(0.0);
    for i in 1..specs.len() {
        let a_bottom = resolve(&specs[i - 1].margin_bottom());
        let b_top = resolve(&specs[i].margin_top());
        if !specs[i - 1].is_blockish() || !specs[i].is_blockish() {
            continue;
        }
        let collapsed = collapse_pair(a_bottom, b_top);
        specs[i].set_margin_top(Length::Px(0.0));
        specs[i - 1].set_margin_bottom(Length::Px(collapsed));
    }
}

/// CSS margin collapse of two adjoining margins (positive + negative rule).
fn collapse_pair(a: f32, b: f32) -> f32 {
    if a >= 0.0 && b >= 0.0 {
        a.max(b)
    } else if a < 0.0 && b < 0.0 {
        a.min(b)
    } else {
        a.max(b) + a.min(b)
    }
}

fn build_subtree(
    cx: &mut LayoutInputCx,
    tree: &mut TaffyTree<LeafMeta>,
    node: NodeId,
    node_map: &mut HashMap<NodeId, TaffyNodeId>,
    clamp_w: Option<f32>,
) -> TaffyNodeId {
    let style = cx.styles.get(&node).cloned().unwrap_or_default();
    let basis = (cx.viewport_w, cx.viewport_h);

    // css-flexbox §4 / css-grid: children of a flex/grid container are
    // blockified — inline-level children become independent items instead of
    // merging into one shared paragraph run (which collapsed flex gaps,
    // `margin-left: auto` and per-item alignment).
    let blockify = matches!(
        style.display,
        VDisplay::Flex | VDisplay::InlineFlex | VDisplay::Grid | VDisplay::InlineGrid
    );
    // Cross-axis fit-content clamp to hand down to this node's children.
    let child_clamp = child_cross_clamp(cx, &style, clamp_w);

    // Classify children into block / paragraph / image specs.
    // `display: contents` promotes the element's children; closed <details>
    // hide everything but the <summary>.
    let mut specs: Vec<ChildSpec> = Vec::new();
    let mut worklist: Vec<NodeId> = cx.dom.children(node).collect();
    worklist.reverse();
    let mut inline_run: Vec<NodeId> = Vec::new();
    while let Some(child) = worklist.pop() {
        let cdata = cx.dom.node(child);
        match &cdata.data {
            crate::dom::NodeData::Text(_) => {
                // Whitespace-only text nodes matter BETWEEN inline elements
                // ("<b>Issue 04</b> <i>Vol. II</i>" keeps its space); runs
                // that end up with no non-whitespace text are dropped by
                // `flush_inline_spec`.
                inline_run.push(child);
            }
            crate::dom::NodeData::Element(_) => {
                let cs = cx.styles.get(&child).cloned().unwrap_or_default();
                if cs.display == VDisplay::None {
                    continue;
                }
                // Closed details: skip children except the summary.
                if cx.dom.node(node).tag() == "details"
                    && !cx.details_open.contains(&node)
                    && cx.dom.node(child).tag() != "summary"
                {
                    continue;
                }
                if cs.display == VDisplay::Contents {
                    // Promote this element's children in place.
                    let grand: Vec<NodeId> = cx.dom.children(child).collect();
                    for g in grand.into_iter().rev() {
                        worklist.push(g);
                    }
                    continue;
                }
                // Inline runs only absorb inline content of flowing boxes:
                // absolutely-positioned elements are blockified per CSS
                // (display:inline computes to block when out of flow) — an
                // empty inline span with position:absolute (the dashboard
                // donut's center hole) otherwise vanished from the tree.
                if cs.display == VDisplay::Inline
                    && !blockify
                    && !matches!(cs.position, VPosition::Absolute | VPosition::Fixed)
                {
                    inline_run.push(child);
                    continue;
                }
                // Block-level (or blockified inline): flush the pending run.
                flush_inline_spec(cx, node, &mut inline_run, &mut specs);
                let is_img = cx.dom.node(child).tag() == "img";
                if is_img {
                    specs.push(ChildSpec::Image(child, cs));
                } else {
                    // Block-level, or a blockified inline child of a flex/grid
                    // container: its own subtree — the child keeps its box
                    // (background, border, padding) and its text becomes its
                    // own paragraph leaf.
                    specs.push(ChildSpec::Block(child, cs));
                }
            }
            _ => {}
        }
    }
    flush_inline_spec(cx, node, &mut inline_run, &mut specs);

    // ::before / ::after pseudo content (css-content-3): pseudo boxes join the
    // owner's layout — `content: ""` is a styled box (toggle knobs, ticks),
    // text merges into the owner's inline run when one exists (badges, hints)
    // or forms the content of its own box otherwise.
    for (which, at_start) in [
        (crate::css::Pseudo::Before, true),
        (crate::css::Pseudo::After, false),
    ] {
        let Some(pstyle) = cx
            .pseudo_styles
            .get(&(node, which))
            .cloned()
            .filter(|s| s.content.is_some())
        else {
            continue;
        };
        let content = pstyle.content.clone().unwrap_or_default();
        let insert_at = if at_start { 0 } else { specs.len() };
        if content.is_empty() {
            specs.insert(
                insert_at,
                ChildSpec::Pseudo {
                    owner: node,
                    pseudo: which,
                    style: pstyle,
                    text: None,
                },
            );
            continue;
        }
        let para_ix = if at_start {
            specs
                .iter()
                .position(|s| matches!(s, ChildSpec::Paragraph { .. }))
        } else {
            specs
                .iter()
                .rposition(|s| matches!(s, ChildSpec::Paragraph { .. }))
        };
        match para_ix {
            Some(ix) => {
                if let ChildSpec::Paragraph { pre, post, .. } = &mut specs[ix] {
                    if at_start {
                        *pre = Some((content, pstyle));
                    } else {
                        *post = Some((content, pstyle));
                    }
                }
            }
            None => {
                specs.insert(
                    insert_at,
                    ChildSpec::Pseudo {
                        owner: node,
                        pseudo: which,
                        style: pstyle,
                        text: Some(content),
                    },
                );
            }
        }
    }

    // Flex/grid `order` reorders items (stable: equal orders keep DOM order).
    if matches!(style.display, VDisplay::Flex | VDisplay::Grid)
        && specs.iter().any(|s| s.order() != 0)
    {
        specs.sort_by_key(|s| s.order());
    }

    // Block-flow margin collapsing: adjacent siblings (+ parent edge when the
    // parent has no padding/border to separate them).
    let mut parent_margin_top_override: Option<Length> = None;
    let parent_is_block_flow = style.display == VDisplay::Block;
    if parent_is_block_flow && specs.iter().any(|s| s.is_blockish()) {
        collapse_sibling_margins(&mut specs, cx.viewport_w);
        let no_separator =
            style.padding[0].resolve(cx.viewport_w) == 0.0 && style.border_width[0] == 0.0;
        if no_separator {
            if let Some(first) = specs.first_mut() {
                let parent_top = style.margin[0].resolve(cx.viewport_w).unwrap_or(0.0);
                let child_top = first.margin_top().resolve(cx.viewport_w).unwrap_or(0.0);
                if first.is_blockish() && (parent_top != 0.0 || child_top != 0.0) {
                    let collapsed = collapse_pair(parent_top, child_top);
                    first.set_margin_top(Length::Px(0.0));
                    // The combined margin sits outside the parent.
                    parent_margin_top_override = Some(Length::Px(collapsed));
                }
            }
        }
    }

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

    let mut taffy_children: Vec<TaffyNodeId> = Vec::with_capacity(specs.len());
    for spec in &specs {
        match spec {
            ChildSpec::Block(id, _) => {
                let tn = build_subtree(cx, tree, *id, node_map, child_clamp);
                taffy_children.push(tn);
            }
            ChildSpec::Image(id, cs) => {
                let src = cx
                    .dom
                    .node(*id)
                    .element()
                    .and_then(|e| e.attr("src"))
                    .unwrap_or("")
                    .to_string();
                let intrinsic = cx.image_sizes.get(&src).copied();
                let tn = tree
                    .new_leaf_with_context(
                        apply_cross_clamp(to_taffy_style(cs, basis, false), cs, child_clamp),
                        LeafMeta::Image {
                            owner: *id,
                            intrinsic,
                        },
                    )
                    .expect("img leaf");
                node_map.insert(*id, tn);
                taffy_children.push(tn);
            }
            ChildSpec::Paragraph {
                run,
                style: owner_style,
                pre,
                post,
            } => {
                let mut st = apply_cross_clamp(
                    to_taffy_style(owner_style, basis, false),
                    owner_style,
                    child_clamp,
                );
                st.display = taffy::Display::Block;
                // The leaf is the container's inline CONTENT and must stay in
                // flow inside it: inheriting the owner's `position: absolute`
                // turned the text into an out-of-flow item measured against
                // the containing block and pinned at the static position (the
                // donut's centered "72%" label rendered at the box's top-left
                // corner).
                st.position = taffy::Position::Static;
                // The leaf IS the container's inline content, not a box of its
                // own: box spacing (margin/padding/border) belongs to the
                // owning container, which taffy already applies when it places
                // the leaf inside the content box. Keeping the owner's box
                // spacing here would apply it twice (e.g. a padded paragraph's
                // text shifted by its padding twice).
                st.margin = Rect::zero();
                st.padding = Rect::zero();
                st.border = Rect::zero();
                // The owner's explicit width/height describe the CONTAINER's
                // box, not the text run: inheriting them made the leaf fill
                // the whole content box, so flex alignment (justify-content /
                // align-items center) had nothing to move — every flex/grid
                // label rendered pinned to its box's top-left corner (the
                // storefront filter tabs) and explicit-height labels sat
                // off-center. The text leaf is content-sized; the container
                // keeps its own size styles.
                st.size = Size {
                    width: Dimension::auto(),
                    height: Dimension::auto(),
                };
                st.min_size = Size {
                    width: LengthPercentageAuto::auto(),
                    height: LengthPercentageAuto::auto(),
                };
                st.max_size = Size {
                    width: LengthPercentageAuto::auto(),
                    height: LengthPercentageAuto::auto(),
                };
                st.aspect_ratio = None;
                // Same for flex item properties: the owner's `flex: 1` grew
                // the text leaf to the full main axis, leaving
                // justify-content nothing to center (the storefront filter
                // tab labels stuck to their left edge).
                st.flex_grow = 0.0;
                st.flex_shrink = 1.0;
                st.flex_basis = Dimension::auto();
                st.align_self = None;
                let tn = tree
                    .new_leaf_with_context(
                        st,
                        LeafMeta::Paragraph {
                            owner: node,
                            run: run.clone(),
                            pre: pre.clone(),
                            post: post.clone(),
                        },
                    )
                    .expect("paragraph leaf");
                taffy_children.push(tn);
            }
            ChildSpec::Pseudo {
                owner: powner,
                pseudo,
                style: pstyle,
                text,
            } => {
                let mut st =
                    apply_cross_clamp(to_taffy_style(pstyle, basis, false), pstyle, child_clamp);
                // An INLINE pseudo box (chevron, badge mark) must flow on the
                // same line as the owner's text, not open a line box of its
                // own (taffy has no inline flow — as a block child it sat on
                // its own line under the text). Take it out of flow; the
                // geometry walk places it after the owner's last text line.
                if text.is_none()
                    && matches!(
                        pstyle.display,
                        crate::style::Display::Inline | crate::style::Display::InlineBlock
                    )
                    && specs
                        .iter()
                        .any(|s| matches!(s, ChildSpec::Paragraph { .. }))
                {
                    st.position = taffy::Position::Absolute;
                }
                let tn = tree
                    .new_leaf_with_context(
                        st,
                        LeafMeta::PseudoText {
                            owner: *powner,
                            pseudo: *pseudo,
                            content: text.clone().unwrap_or_default(),
                        },
                    )
                    .expect("pseudo leaf");
                taffy_children.push(tn);
            }
        }
    }

    // A block element whose content is a single inline run IS the text leaf:
    // taffy then sizes it by measuring the paragraph directly (like real
    // engines), instead of wrapping an empty-sized container around a leaf.
    if taffy_children.is_empty() {
        if let Some(ChildSpec::Paragraph { run, pre, post, .. }) = specs.first() {
            let tn = tree
                .new_leaf_with_context(
                    to_taffy_style(&style, basis, false),
                    LeafMeta::Paragraph {
                        owner: node,
                        run: run.clone(),
                        pre: pre.clone(),
                        post: post.clone(),
                    },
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

    let mut parent_style_final = style.clone();
    if let Some(m) = parent_margin_top_override {
        parent_style_final.margin[0] = m;
    }

    let tn = tree
        .new_with_children(
            apply_cross_clamp(
                to_taffy_style(&parent_style_final, basis, false),
                &style,
                clamp_w,
            ),
            &taffy_children,
        )
        .expect("container node");
    node_map.insert(node, tn);
    tn
}

/// Cross-axis (width) fit-content clamp handed to the children of a container.
///
/// css-flexbox §9.4.4: a flex item whose cross size is `auto` and whose cross
/// alignment is not `stretch` resolves to **fit-content** — min(max-content,
/// available cross space). Taffy sizes such items at plain max-content (it
/// only stretches on `stretch`), which blew centered cards out to their
/// unwrapped text width (a 280px viewport rendered a 596px hero card). The
/// same clamp applies to grid items in content-sized tracks. Expressed as a
/// max-width on the item so explicit widths still win.
fn child_cross_clamp(
    cx: &LayoutInputCx,
    parent: &ComputedStyle,
    parent_clamp: Option<f32>,
) -> Option<f32> {
    use crate::style::FlexDirection as FD;
    let is_column_flex = matches!(parent.display, VDisplay::Flex | VDisplay::InlineFlex)
        && matches!(parent.flex_direction, FD::Column | FD::ColumnReverse)
        && !matches!(parent.align_items, crate::style::AlignKeyword::Stretch);
    let is_grid = matches!(parent.display, VDisplay::Grid | VDisplay::InlineGrid);
    if !is_column_flex && !is_grid {
        return None;
    }
    let mut outer = cx.viewport_w;
    if let Length::Px(v) = parent.width {
        outer = outer.min(v);
    }
    if let Length::Px(v) = parent.max_width {
        outer = outer.min(v);
    }
    if let Some(rc) = parent_clamp {
        outer = outer.min(rc);
    }
    let inner = outer
        - parent.padding[3].resolve(cx.viewport_w)
        - parent.padding[1].resolve(cx.viewport_w)
        - parent.border_width[3]
        - parent.border_width[1];
    Some(inner.max(0.0))
}

/// Cap an auto-width taffy style at `clamp_w` (fit-content clamp).
fn apply_cross_clamp(
    mut st: taffy::Style,
    s: &ComputedStyle,
    clamp_w: Option<f32>,
) -> taffy::Style {
    let Some(w) = clamp_w else { return st };
    if matches!(s.width, Length::Auto) {
        // No public variant access on LengthPercentageAuto: resolve instead —
        // Some(v) = a concrete cap already set, None = auto (no cap).
        st.max_size.width = match st.max_size.width.resolve_to_option(w, |_, b| b) {
            Some(v) if v > w => LengthPercentageAuto::length(w),
            Some(_) => st.max_size.width,
            None => LengthPercentageAuto::length(w),
        };
    }
    st
}

/// Flush the pending inline run as a paragraph spec (style = owner's).
fn flush_inline_spec(
    cx: &LayoutInputCx,
    owner: NodeId,
    run: &mut Vec<NodeId>,
    specs: &mut Vec<ChildSpec>,
) {
    if run.is_empty() {
        return;
    }
    let has_text = run.iter().any(|&n| {
        let d = cx.dom.node(n);
        if d.is_text() {
            !d.text().map(|t| t.trim().is_empty()).unwrap_or(true)
        } else {
            has_inline_text(cx.dom, n)
        }
    });
    let run_taken = std::mem::take(run);
    if !has_text {
        return;
    }
    let style = cx.styles.get(&owner).cloned().unwrap_or_default();
    specs.push(ChildSpec::Paragraph {
        run: run_taken,
        style,
        pre: None,
        post: None,
    });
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
#[derive(Debug, Clone)]
pub enum InlinePiece {
    Text {
        text: String,
        style_node: NodeId,
    },
    /// Pseudo-element text (::before/::after): styled directly, no DOM node.
    Styled {
        text: String,
        style: ComputedStyle,
    },
}

/// Inline pieces of a run plus the owner's ::before/::after text.
pub fn pieces_with_pseudo(
    dom: &crate::dom::Dom,
    run: &[NodeId],
    ws: VWhiteSpace,
    pre: Option<&(String, ComputedStyle)>,
    post: Option<&(String, ComputedStyle)>,
) -> Vec<InlinePiece> {
    let mut out = Vec::new();
    if let Some((text, style)) = pre {
        if !text.is_empty() {
            out.push(InlinePiece::Styled {
                text: text.clone(),
                style: style.clone(),
            });
        }
    }
    out.extend(collect_inline_pieces(dom, run, ws));
    if let Some((text, style)) = post {
        if !text.is_empty() {
            out.push(InlinePiece::Styled {
                text: text.clone(),
                style: style.clone(),
            });
        }
    }
    out
}

/// Collect inline pieces with `white-space`-aware collapsing. Each piece's
/// `style_node` is the nearest *element* ancestor (text nodes have no
/// computed style of their own; the styling element wins).
pub fn collect_inline_pieces(
    dom: &crate::dom::Dom,
    run: &[NodeId],
    ws: VWhiteSpace,
) -> Vec<InlinePiece> {
    let mut out = Vec::new();
    fn nearest_element(dom: &crate::dom::Dom, mut n: NodeId) -> NodeId {
        while !dom.node(n).is_element() {
            match dom.parent(n) {
                Some(p) => n = p,
                None => return n,
            }
        }
        n
    }
    fn visit(dom: &crate::dom::Dom, n: NodeId, ws: VWhiteSpace, out: &mut Vec<InlinePiece>) {
        let d = dom.node(n);
        match &d.data {
            crate::dom::NodeData::Text(t) => {
                let text = collapse_ws(t, ws);
                if !text.is_empty() {
                    out.push(InlinePiece::Text {
                        text,
                        style_node: nearest_element(dom, n),
                    });
                }
            }
            crate::dom::NodeData::Element(_) => {
                for c in dom.children(n) {
                    visit(dom, c, ws, out);
                }
            }
            _ => {}
        }
    }
    for &n in run {
        visit(dom, n, ws, &mut out);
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
    if matches!(
        ws,
        VWhiteSpace::Normal | VWhiteSpace::Nowrap | VWhiteSpace::PreLine
    ) {
        // Collapse modes trim the run-edge spaces (line start/end); pre modes
        // keep them.
        if let Some(InlinePiece::Text { text, .. }) = merged.first_mut() {
            *text = text.trim_start_matches(' ').to_string();
        }
        if let Some(InlinePiece::Text { text, .. }) = merged.last_mut() {
            *text = text.trim_end_matches(' ').to_string();
        }
    }
    // Drop pieces emptied by the trimming (and empty whitespace-only runs).
    merged.retain(|p| !matches!(p, InlinePiece::Text { text, .. } if text.is_empty()));
    merged
}

pub fn collapse_ws(t: &str, ws: VWhiteSpace) -> String {
    match ws {
        VWhiteSpace::Pre | VWhiteSpace::PreWrap => return t.to_string(),
        VWhiteSpace::PreLine => {
            // Collapse spaces/tabs, preserve segment breaks (newlines).
            let mut out = String::with_capacity(t.len());
            let mut last_ws = false;
            for c in t.chars() {
                if c == '\n' {
                    out.push('\n');
                    last_ws = false;
                } else if c.is_whitespace() {
                    if !last_ws {
                        out.push(' ');
                    }
                    last_ws = true;
                } else {
                    out.push(c);
                    last_ws = false;
                }
            }
            return out;
        }
        _ => {}
    }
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

/// Concatenate pieces into styled runs for parley: exact byte ranges per piece.
pub fn pieces_to_runs(
    pieces: &[InlinePiece],
    styles: &HashMap<NodeId, ComputedStyle>,
) -> (String, Vec<(String, ComputedStyle)>) {
    let mut text = String::new();
    let mut runs = Vec::new();
    for p in pieces {
        match p {
            InlinePiece::Text {
                text: t,
                style_node,
            } => {
                let st = styles.get(style_node).cloned().unwrap_or_default();
                text.push_str(t);
                runs.push((t.clone(), st));
            }
            InlinePiece::Styled { text: t, style } => {
                text.push_str(t);
                runs.push((t.clone(), style.clone()));
            }
        }
    }
    (text, runs)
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
        VPosition::Absolute => Position::Absolute,
        // taffy positions Fixed relative to the root/viewport, which matches
        // CSS closely enough for the paint-time scroll reset we apply.
        VPosition::Fixed => Position::Fixed,
        VPosition::Sticky => Position::Sticky,
        VPosition::Relative => Position::Relative,
        VPosition::Static => Position::Static,
    };
    let mut st = Style::default();
    st.display = display;
    st.position = position;
    st.align_self = s.align_self.map(|a| align_of(&a, true));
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
        if let Some(t) = &s.grid_auto_columns {
            st.grid_auto_columns = t.tracks.iter().map(track_pair).collect();
        }
        if let Some(t) = &s.grid_auto_rows {
            st.grid_auto_rows = t.tracks.iter().map(track_pair).collect();
        }
        st.grid_column = Line {
            start: grid_placement_of(&s.grid_col.start),
            end: grid_placement_of(&s.grid_col.end),
        };
        st.grid_row = Line {
            start: grid_placement_of(&s.grid_row.start),
            end: grid_placement_of(&s.grid_row.end),
        };
    }
    // Grid PLACEMENT belongs to grid items (children of a grid container),
    // not to the grid itself — it must be set on every element's taffy style
    // regardless of its own display (taffy ignores it outside grids).
    // Previously it was only applied inside the `display: grid` branch, so
    // `grid-column: 1 / -1` never reached taffy: the forms demo's spanning
    // header collapsed to one column and the left panel landed in column 2.
    st.grid_column = Line {
        start: grid_placement_of(&s.grid_col.start),
        end: grid_placement_of(&s.grid_col.end),
    };
    st.grid_row = Line {
        start: grid_placement_of(&s.grid_row.start),
        end: grid_placement_of(&s.grid_row.end),
    };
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

fn grid_placement_of(g: &crate::decl::GridLine) -> taffy::style::GridPlacement {
    use taffy::style::GridPlacement as GP;
    match g {
        crate::decl::GridLine::Auto => GP::Auto,
        crate::decl::GridLine::Line(i) => GP::from_line_index(*i as i16),
        crate::decl::GridLine::Span(n) => GP::from_span((*n as u16).max(1)),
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
