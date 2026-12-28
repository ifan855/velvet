//! Document facade: the embedder API. Owns the DOM, stylesheets, cascade,
//! layout, animation timeline and paint. One restyle chokepoint feeds both
//! transitions and keyframe animations, so any state change animates.

use crate::anim::{start_animations, AnimationTimeline};
use crate::css::{parse_stylesheet, KeyframesRule, Origin, Pseudo, Stylesheet};
use crate::dom::{Dom, NodeId};
use crate::html::parse_html;
use crate::layout::{self, LayoutInputCx, LayoutResult, ParagraphPaint};
use crate::paint::{paint, HitBox, PaintCx};
use crate::style::{
    compute_styles, CascadeInput, ComputedStyle, ElementState, MatchCandidate, MediaEnv, Sheet,
};
use crate::text::TextEngine;
use std::collections::HashMap;

/// Events surfaced to the embedder.
#[derive(Debug, Clone)]
pub enum UiEvent {
    Click {
        node: NodeId,
        tag: String,
        id: Option<String>,
        classes: Vec<String>,
        value: Option<String>,
        x: f32,
        y: f32,
    },
    Input {
        node: NodeId,
        value: String,
    },
}

pub struct Document {
    pub dom: Dom,
    pub text: TextEngine,
    /// Embedder asset loader (fonts from @font-face src, images from src/url()).
    pub asset_loader: Option<Box<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>>,
    ua_sheet: Sheet,
    sheets: Vec<Sheet>,
    keyframes: HashMap<String, KeyframesRule>,
    styles: HashMap<NodeId, ComputedStyle>,
    pseudo_styles: HashMap<(NodeId, Pseudo), ComputedStyle>,
    layout: Option<LayoutResult>,
    viewport: (f32, f32),
    dpr: f32,
    dark: bool,
    reduced_motion: bool,
    pub states: HashMap<NodeId, ElementState>,
    timeline: AnimationTimeline,
    pub scroll_offsets: HashMap<NodeId, (f32, f32)>,
    pub images: HashMap<String, peniko::ImageBrush>,
    pub image_sizes: HashMap<String, (f32, f32)>,
    pub values: HashMap<NodeId, String>,
    hit_boxes: Vec<HitBox>,
    dirty_style: bool,
    dirty_layout: bool,
    now: f64,
    last_hover: Option<NodeId>,
    last_active: Option<NodeId>,
    pub root_font_size: f32,
}

impl Document {
    pub fn new() -> Self {
        let ua = parse_stylesheet(crate::ua::UA_STYLESHEET, 0);
        Document {
            dom: Dom::new(),
            text: TextEngine::new(),
            asset_loader: None,
            ua_sheet: Sheet {
                origin: Origin::UserAgent,
                sheet: ua,
            },
            sheets: Vec::new(),
            keyframes: HashMap::new(),
            styles: HashMap::new(),
            pseudo_styles: HashMap::new(),
            layout: None,
            viewport: (800.0, 600.0),
            dpr: 1.0,
            dark: false,
            reduced_motion: false,
            states: HashMap::new(),
            timeline: AnimationTimeline::default(),
            scroll_offsets: HashMap::new(),
            images: HashMap::new(),
            image_sizes: HashMap::new(),
            values: HashMap::new(),
            hit_boxes: Vec::new(),
            dirty_style: true,
            dirty_layout: true,
            now: 0.0,
            last_hover: None,
            last_active: None,
            root_font_size: 16.0,
        }
    }

    // -- content -----------------------------------------------------------

    pub fn set_html(&mut self, html: &str) {
        self.dom = parse_html(html);
        // Author stylesheet from <style> elements (document order).
        let mut author_css = String::new();
        for el in self.dom.descendants(self.dom.document) {
            if self.dom.node(el).tag() == "style" {
                author_css.push_str(&self.dom.text_content(el));
                author_css.push('\n');
            }
        }
        if !author_css.trim().is_empty() {
            self.set_stylesheet(Origin::Author, &author_css);
        }
        self.states.clear();
        self.values.clear();
        // Initial form state from attributes.
        for el in self.dom.descendants(self.dom.document) {
            let mut st = ElementState::default();
            let node_data = self.dom.node(el).element();
            if let Some(e) = node_data {
                if e.attr("disabled").is_some() {
                    st.disabled = true;
                }
                if e.attr("checked").is_some() {
                    st.checked = true;
                }
                if let Some(ph) = e.attr("placeholder") {
                    if !ph.is_empty() {
                        st.placeholder_shown = true;
                    }
                }
            }
            self.states.insert(el, st);
            if let Some(e) = node_data {
                if let Some(v) = e.attr("value") {
                    self.values.insert(el, v.to_string());
                }
            }
        }
        self.timeline = AnimationTimeline::default();
        self.dirty_style = true;
        self.dirty_layout = true;
    }

    pub fn set_stylesheet(&mut self, origin: Origin, css: &str) {
        let sheet = parse_stylesheet(css, 1000);
        self.sheets.retain(|s| s.origin != origin);
        self.sheets.push(Sheet { origin, sheet });
        self.collect_keyframes_and_fonts();
        self.dirty_style = true;
    }

    fn collect_keyframes_and_fonts(&mut self) {
        self.keyframes.clear();
        let mut rules = Vec::new();
        rules.extend(self.ua_sheet.sheet.rules.clone());
        for s in &self.sheets {
            rules.extend(s.sheet.rules.clone());
        }
        crate::css::walk_rules(&rules, &mut |r| match r {
            crate::css::Rule::Keyframes(k) => {
                self.keyframes.insert(k.name.clone(), k.clone());
            }
            crate::css::Rule::FontFace(ff) => {
                if !ff.src.is_empty() && !ff.family.is_empty() {
                    if let Some(loader) = &self.asset_loader {
                        if let Some(bytes) = loader(&ff.src) {
                            self.text.register_font_as(bytes, &ff.family, ff.weight);
                        }
                    }
                }
            }
            _ => {}
        });
    }

    pub fn keyframes(&self) -> &HashMap<String, KeyframesRule> {
        &self.keyframes
    }

    // -- environment -------------------------------------------------------

    pub fn set_viewport(&mut self, w: f32, h: f32, dpr: f32) {
        if self.viewport != (w, h) || self.dpr != dpr {
            self.viewport = (w, h);
            self.dpr = dpr;
            self.dirty_style = true; // media queries depend on size
            self.dirty_layout = true;
        }
    }

    pub fn set_theme(&mut self, dark: bool) {
        if self.dark != dark {
            self.dark = dark;
            self.dirty_style = true;
        }
    }

    pub fn set_reduced_motion(&mut self, v: bool) {
        self.reduced_motion = v;
    }

    pub fn register_font(&mut self, bytes: Vec<u8>) {
        self.text.register_font(bytes);
        self.dirty_layout = true;
    }

    pub fn register_font_as(&mut self, bytes: Vec<u8>, family: &str, weight: Option<f32>) {
        self.text.register_font_as(bytes, family, weight);
        self.dirty_layout = true;
    }

    pub fn register_image(&mut self, url: &str, bytes: &[u8]) {
        if let Ok(img) = image::load_from_memory(bytes) {
            let rgba = img.to_rgba8();
            let (w, h) = (rgba.width(), rgba.height());
            let data: peniko::Blob<u8> = peniko::Blob::new(std::sync::Arc::new(rgba.into_raw()));
            let id = peniko::ImageData {
                data,
                format: peniko::ImageFormat::Rgba8,
                alpha_type: peniko::ImageAlphaType::Alpha,
                width: w,
                height: h,
            };
            self.image_sizes
                .insert(url.to_string(), (w as f32, h as f32));
            self.images
                .insert(url.to_string(), peniko::ImageBrush::new(id));
            self.dirty_layout = true;
        }
    }

    // -- the restyle chokepoint --------------------------------------------

    fn media_env(&self) -> MediaEnv {
        MediaEnv {
            width: self.viewport.0,
            height: self.viewport.1,
            dark: self.dark,
            reduced_motion: self.reduced_motion,
        }
    }

    pub fn restyle(&mut self) {
        let env = self.media_env();
        let mut sheets: Vec<Sheet> = vec![self.ua_sheet.clone()];
        sheets.extend(self.sheets.clone());
        let candidates: Vec<MatchCandidate> = crate::style::flatten_sheets(&sheets, &env);

        let input = CascadeInput {
            dom: &self.dom,
            candidates: &candidates,
            states: &self.states,
            viewport_w: self.viewport.0,
            viewport_h: self.viewport.1,
            dark: self.dark,
            reduced_motion: self.reduced_motion,
        };
        let out = compute_styles(&input);
        self.root_font_size = out.root_font_size;

        // Transition sync per element (before-change = previous computed style
        // combined with currently-running transition values).
        let old = std::mem::replace(&mut self.styles, out.styles);
        let node_ids: Vec<NodeId> = self.styles.keys().copied().collect();
        for node in node_ids {
            let new_style = self.styles[&node].clone();
            let before = old.get(&node).cloned().map(|mut b| {
                // before-change style: overlay current transition values
                for (n, t) in &self.timeline.transitions {
                    if *n == node {
                        let v = self.timeline.transition_value(t, self.now);
                        crate::anim::apply_prop(&mut b, &t.prop, &v);
                    }
                }
                b
            });
            self.timeline
                .sync_transitions(node, before.as_ref(), &new_style, self.now);
            start_animations(
                &mut self.timeline,
                node,
                &new_style,
                &self.keyframes,
                self.now,
                self.reduced_motion,
            );
        }

        self.pseudo_styles = out.pseudos;
        self.dirty_layout = true;
        self.dirty_style = false;
    }

    /// Effective styles for layout/paint: cascade result + animation overrides.
    pub fn effective_styles(&self) -> HashMap<NodeId, ComputedStyle> {
        let mut out = self.styles.clone();
        for (node, a) in &self.timeline.anims {
            if let Some(style) = out.get_mut(node) {
                for prop in animated_props(a) {
                    if let Some(v) = self.timeline.anim_value(a, &prop, self.now) {
                        crate::anim::apply_prop(style, &prop, &v);
                    }
                }
            }
        }
        for (node, t) in &self.timeline.transitions {
            if let Some(style) = out.get_mut(node) {
                let v = self.timeline.transition_value(t, self.now);
                crate::anim::apply_prop(style, &t.prop, &v);
            }
        }
        out
    }

    // -- frame tick --------------------------------------------------------

    /// Advance the animation clock. Returns true if the frame needs repaint.
    pub fn tick(&mut self, now: f64) -> bool {
        self.now = now;
        if self.dirty_style {
            self.restyle();
        }
        let animating = self.timeline.tick(now);
        if animating {
            self.dirty_layout = true;
        }
        if self.dirty_layout {
            true
        } else {
            false
        }
    }

    pub fn is_animating(&self) -> bool {
        !self.timeline.transitions.is_empty() || !self.timeline.anims.is_empty()
    }

    // -- layout + paint ----------------------------------------------------

    pub fn ensure_layout(&mut self) {
        if !self.dirty_layout && self.layout.is_some() {
            return;
        }
        let styles = self.effective_styles();
        let image_sizes = self.image_sizes.clone();
        let mut cx = LayoutInputCx {
            dom: &self.dom,
            styles: &styles,
            text: &mut self.text,
            viewport_w: self.viewport.0,
            viewport_h: self.viewport.1,
            dpr_scale: self.dpr,
            image_sizes: &image_sizes,
        };
        let mut result = layout::layout_document(&mut cx);
        // ::before/::after pseudo paragraphs.
        let dpr = self.dpr;
        let pseudo_pairs: Vec<(NodeId, Pseudo)> = self.pseudo_styles.keys().copied().collect();
        for (node, pseudo) in pseudo_pairs {
            let pstyle = self.pseudo_styles[&(node, pseudo)].clone();
            let Some(content) = pstyle.content.clone() else {
                continue;
            };
            if content.trim().is_empty() {
                continue;
            }
            let Some(&geom) = result.geometry.get(&node) else {
                continue;
            };
            let w = geom.w - pstyle.padding[3].resolve(geom.w) - pstyle.padding[1].resolve(geom.w);
            let tlayout = self
                .text
                .build_layout(&content, &pstyle, dpr, Some(w.max(1.0)));
            let pos = match pseudo {
                Pseudo::Before => (
                    geom.x + pstyle.padding[3].resolve(geom.w),
                    geom.y + pstyle.padding[0].resolve(geom.w),
                ),
                _ => {
                    let h = tlayout.height() / dpr;
                    (
                        geom.x + pstyle.padding[3].resolve(geom.w),
                        geom.y + geom.h - pstyle.padding[2].resolve(geom.w) - h,
                    )
                }
            };
            result.paragraphs.push(ParagraphPaint {
                owner: node,
                layout: tlayout,
                pos,
                clamp: 0,
            });
        }
        self.layout = Some(result);
        self.dirty_layout = false;
    }

    /// Render the current frame into a Vello scene. Records hit boxes.
    pub fn render(&mut self, scene: &mut vello::Scene) {
        self.ensure_layout();
        let styles_map = self.effective_styles();
        let layout = self.layout.as_ref().unwrap();
        let cx = PaintCx {
            dom: &self.dom,
            styles: &styles_map,
            pseudo_styles: &self.pseudo_styles,
            layout,
            images: &self.images,
            scroll_offsets: &self.scroll_offsets,
            viewport: self.viewport,
            dpr_scale: self.dpr,
        };
        let mut hit = Vec::new();
        paint(&cx, scene, &mut hit);
        self.hit_boxes = hit;
    }

    // -- input -------------------------------------------------------------

    pub fn hit_test(&self, x: f32, y: f32) -> Option<NodeId> {
        for hb in self.hit_boxes.iter().rev() {
            if x >= hb.rect.x0 as f32
                && x <= hb.rect.x1 as f32
                && y >= hb.rect.y0 as f32
                && y <= hb.rect.y1 as f32
            {
                return Some(hb.node);
            }
        }
        None
    }

    fn update_hover(&mut self, target: Option<NodeId>) {
        // hover chain: target + ancestors
        let mut chain: Vec<NodeId> = Vec::new();
        if let Some(t) = target {
            chain.push(t);
            for a in self.dom.ancestors(t) {
                chain.push(a);
            }
        }
        let mut changed = false;
        for (&n, st) in self.states.iter_mut() {
            let should = chain.contains(&n);
            if st.hover != should {
                st.hover = should;
                changed = true;
            }
        }
        // :focus-within chain follows focus
        if let Some(f) = self.focus_node() {
            let mut focus_within: Vec<NodeId> = vec![f];
            for a in self.dom.ancestors(f) {
                focus_within.push(a);
            }
            for (&n, st) in self.states.iter_mut() {
                let should = focus_within.contains(&n);
                if st.focus_within != should {
                    st.focus_within = should;
                    changed = true;
                }
            }
        }
        self.last_hover = target;
        if changed {
            self.dirty_style = true;
        }
    }

    fn focus_node(&self) -> Option<NodeId> {
        self.states.iter().find(|(_, s)| s.focus).map(|(n, _)| *n)
    }

    /// Mouse moved to (x, y). Returns true if hover state changed.
    pub fn pointer_move(&mut self, x: f32, y: f32) -> bool {
        let target = self.hit_test(x, y);
        let before = self.last_hover;
        self.update_hover(target);
        before != target || self.dirty_style
    }

    pub fn pointer_down(&mut self, x: f32, y: f32) {
        if let Some(t) = self.hit_test(x, y) {
            self.last_active = Some(t);
            let mut chain: Vec<NodeId> = vec![t];
            for a in self.dom.ancestors(t) {
                chain.push(a);
            }
            for (&n, st) in self.states.iter_mut() {
                st.active = chain.contains(&n);
            }
            self.dirty_style = true;
        }
    }

    /// Mouse released. Returns resulting click events (target node etc.).
    pub fn pointer_up(&mut self, x: f32, y: f32) -> Vec<UiEvent> {
        let mut events = Vec::new();
        for st in self.states.values_mut() {
            st.active = false;
        }
        if let Some(t) = self.hit_test(x, y) {
            // Click: focus + toggle controls.
            self.set_focus(t);
            let tag = self.dom.node(t).tag().to_string();
            let clickable_tag = matches!(
                tag.as_str(),
                "button" | "a" | "input" | "summary" | "label" | "option"
            );
            if clickable_tag {
                // checkbox / radio toggle
                if tag == "input" {
                    let ty = self
                        .dom
                        .node(t)
                        .element()
                        .and_then(|e| e.attr("type"))
                        .unwrap_or("text")
                        .to_ascii_lowercase();
                    if ty == "checkbox" {
                        let st = self.states.entry(t).or_default();
                        st.checked = !st.checked;
                        self.dirty_style = true;
                    } else if ty == "radio" {
                        for (&n, st) in self.states.iter_mut() {
                            let is_same_group = self.dom.node(n).element().and_then(|e| {
                                e.attr("type").map(|t| t.eq_ignore_ascii_case("radio"))
                            }) == Some(true)
                                && self.dom.node(n).element().and_then(|e| e.attr("name"))
                                    == self.dom.node(t).element().and_then(|e| e.attr("name"));
                            if n == t && is_same_group {
                                st.checked = true;
                            } else if is_same_group {
                                st.checked = false;
                            }
                        }
                        self.dirty_style = true;
                    }
                }
                let e = self.dom.node(t).element();
                events.push(UiEvent::Click {
                    node: t,
                    tag: tag.clone(),
                    id: e.and_then(|el| el.id()).map(|s| s.to_string()),
                    classes: e
                        .map(|el| el.class_list().map(|s| s.to_string()).collect())
                        .unwrap_or_default(),
                    value: self.values.get(&t).cloned(),
                    x,
                    y,
                });
            }
        }
        self.dirty_style = true;
        events
    }

    pub fn set_focus(&mut self, node: NodeId) {
        for (n, st) in self.states.iter_mut() {
            st.focus = *n == node;
            if *n != node {
                st.focus_visible = false;
            }
        }
        if let Some(st) = self.states.get_mut(&node) {
            st.focus_visible = true;
        }
        self.dirty_style = true;
    }

    pub fn clear_focus(&mut self) {
        for st in self.states.values_mut() {
            st.focus = false;
            st.focus_visible = false;
        }
        self.dirty_style = true;
    }

    /// Wheel/trackpad scroll at (x, y) by (dx, dy) in px.
    pub fn scroll(&mut self, x: f32, y: f32, dx: f32, dy: f32) -> bool {
        let mut target = self.hit_test(x, y);
        // Walk up from the hit to find the innermost scrollable.
        while let Some(t) = target {
            let scrollable = self
                .styles
                .get(&t)
                .map(|s| {
                    matches!(
                        s.overflow_y,
                        crate::style::Overflow::Scroll | crate::style::Overflow::Auto
                    )
                })
                .unwrap_or(false);
            if scrollable {
                let content = self
                    .layout
                    .as_ref()
                    .and_then(|l| l.scroll_content.get(&t))
                    .copied()
                    .unwrap_or((0.0, 0.0));
                let box_h = self
                    .layout
                    .as_ref()
                    .and_then(|l| l.geometry.get(&t))
                    .map(|g| g.h)
                    .unwrap_or(0.0);
                let max = (content.1 - box_h).max(0.0);
                let cur = self.scroll_offsets.entry(t).or_insert((0.0, 0.0));
                let old = cur.1;
                cur.1 = (cur.1 + dy).clamp(0.0, max);
                cur.0 = (cur.0 + dx).max(0.0);
                return cur.1 != old;
            }
            target = self.dom.parent(t);
        }
        false
    }

    pub fn scroll_root(&mut self, dy: f32) -> bool {
        let root = self
            .dom
            .element_children(self.dom.document)
            .next()
            .unwrap_or(self.dom.document);
        let content = self
            .layout
            .as_ref()
            .map(|l| l.root_content_height)
            .unwrap_or(0.0);
        let box_h = self.viewport.1;
        let max = (content - box_h).max(0.0);
        let cur = self.scroll_offsets.entry(root).or_insert((0.0, 0.0));
        let old = cur.1;
        cur.1 = (cur.1 + dy).clamp(0.0, max);
        cur.1 != old
    }

    /// Keyboard text input into the focused input/textarea.
    pub fn key_input(&mut self, ch: char) -> bool {
        let Some(f) = self.focus_node() else {
            return false;
        };
        let tag = self.dom.node(f).tag();
        if tag != "input" && tag != "textarea" {
            return false;
        }
        let entry = self.values.entry(f).or_default();
        entry.push(ch);
        self.dirty_style = true;
        true
    }

    pub fn key_backspace(&mut self) -> bool {
        let Some(f) = self.focus_node() else {
            return false;
        };
        let tag = self.dom.node(f).tag();
        if tag != "input" && tag != "textarea" {
            return false;
        }
        if let Some(v) = self.values.get_mut(&f) {
            v.pop();
        }
        self.dirty_style = true;
        true
    }

    pub fn control_value(&self, node: NodeId) -> Option<String> {
        self.values.get(&node).cloned()
    }

    /// Border-box geometry of a node (x, y, w, h) after the last render.
    pub fn geometry_of(&self, node: NodeId) -> Option<(f32, f32, f32, f32)> {
        self.layout
            .as_ref()
            .and_then(|l| l.geometry.get(&node))
            .map(|g| (g.x, g.y, g.w, g.h))
    }

    /// Number of laid-out text paragraphs (debugging).
    pub fn paragraph_count(&self) -> usize {
        self.layout
            .as_ref()
            .map(|l| l.paragraphs.len())
            .unwrap_or(0)
    }

    /// Owner node ids of laid-out paragraphs (debugging).
    pub fn paragraph_owners(&self) -> Vec<NodeId> {
        self.layout
            .as_ref()
            .map(|l| l.paragraphs.iter().map(|p| p.owner).collect())
            .unwrap_or_default()
    }

    /// (owner, x, y, w, h) of laid-out paragraphs (debugging).
    pub fn paragraph_debug(&self) -> Vec<(NodeId, f32, f32, f32, f32)> {
        self.layout
            .as_ref()
            .map(|l| {
                l.paragraphs
                    .iter()
                    .map(|p| {
                        (
                            p.owner,
                            p.pos.0,
                            p.pos.1,
                            p.layout.width(),
                            p.layout.height(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn viewport(&self) -> (f32, f32) {
        self.viewport
    }

    pub fn dpr(&self) -> f32 {
        self.dpr
    }
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

fn animated_props(a: &crate::anim::RunningAnim) -> Vec<crate::css::PropertyId> {
    let mut out = Vec::new();
    for f in &a.keyframes.frames {
        for d in &f.decls {
            if !out.contains(&d.prop) {
                out.push(d.prop.clone());
            }
        }
    }
    out
}
