//! Document facade: the embedder API. Owns the DOM, stylesheets, cascade,
//! layout, animation timeline and paint. One restyle chokepoint feeds both
//! transitions and keyframe animations, so any state change animates.

use crate::anim::{start_animations, AnimationTimeline};
use crate::css::{parse_stylesheet, KeyframesRule, Origin, Pseudo, Stylesheet};
use crate::dom::{Dom, NodeId};
use crate::html::parse_html;
use crate::layout::{self, LayoutInputCx, LayoutResult, ParagraphPaint};
use crate::paint::{paint, paint_popup, HitBox, PaintCx, PopupState};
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

/// Event phase during dispatch (DOM capture/bubble model).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventPhase {
    Capture,
    Target,
    Bubble,
}

#[derive(Debug, Clone)]
pub enum EventKind {
    Click {
        x: f32,
        y: f32,
        value: Option<String>,
    },
    Input {
        value: String,
    },
    Change {
        value: String,
    },
}

/// A dispatched event walking the tree through capture → target → bubble.
/// The handler may set `stop: true` to halt further dispatch.
#[derive(Debug)]
pub struct Event {
    pub kind: EventKind,
    pub target: NodeId,
    pub current_target: NodeId,
    pub phase: EventPhase,
    pub stop: bool,
}

type EventHandler = Box<dyn FnMut(&mut Event)>;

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
    /// Open `<details>` elements (a closed details shows only its summary).
    pub details_open: std::collections::HashSet<NodeId>,
    /// Open select popup: (select node, popup paint state).
    popup: Option<PopupState>,
    hit_boxes: Vec<HitBox>,
    dirty_style: bool,
    dirty_layout: bool,
    /// Scene changed without a style/layout pass (e.g. a scroll offset moved).
    /// Cheapest dirty tier: repaint only, no cascade, no relayout.
    dirty_paint: bool,
    now: f64,
    last_hover: Option<NodeId>,
    last_active: Option<NodeId>,
    event_handler: Option<EventHandler>,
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
            details_open: std::collections::HashSet::new(),
            popup: None,
            hit_boxes: Vec::new(),
            dirty_style: true,
            dirty_layout: true,
            dirty_paint: false,
            now: 0.0,
            last_hover: None,
            last_active: None,
            event_handler: None,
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
        self.details_open.clear();
        self.popup = None;
        // Drop everything derived from the previous document: computed styles
        // (otherwise the first cascade of the new page diff-styles against the
        // old page and spawns ghost transitions), layout geometry, hit boxes
        // and scroll positions (node ids are fresh per parse anyway).
        self.styles.clear();
        self.pseudo_styles.clear();
        self.layout = None;
        self.hit_boxes.clear();
        self.scroll_offsets.clear();
        self.dirty_paint = false;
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
                // :placeholder-shown matches only while the placeholder is
                // actually displayed (empty value), per css-selectors-4.
                if let Some(ph) = e.attr("placeholder") {
                    if !ph.is_empty()
                        && e.attr("value").map(|v| v.is_empty()).unwrap_or(true)
                        && !self.values.contains_key(&el)
                    {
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
            // Selects: default to the first option's label.
            if self.dom.node(el).tag() == "select" {
                let first: Option<String> = self
                    .dom
                    .element_children(el)
                    .find(|c| self.dom.node(*c).tag() == "option")
                    .map(|o| {
                        self.dom
                            .node(o)
                            .element()
                            .and_then(|e| e.attr("value"))
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| self.dom.text_content(o).trim().to_string())
                    });
                if let Some(v) = first {
                    self.values.insert(el, v);
                }
            }
        }
        self.timeline = AnimationTimeline::default();
        self.dirty_style = true;
        self.dirty_layout = true;
        self.auto_load_images();
    }

    pub fn set_stylesheet(&mut self, origin: Origin, css: &str) {
        let sheet = parse_stylesheet(css, 1000);
        // @import: synchronous resolution through the embedder asset loader.
        let mut rules = sheet.rules;
        if rules
            .iter()
            .any(|r| matches!(r, crate::css::Rule::Import(_)))
        {
            let mut resolved: Vec<crate::css::Rule> = Vec::new();
            resolve_imports(rules, &self.asset_loader, &mut resolved, 0);
            rules = resolved;
        }
        let sheet = Stylesheet { rules };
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

    /// Set the viewport size and device pixel ratio.
    ///
    /// `w`/`h` are in **CSS pixels**; `dpr` is the device pixel ratio the
    /// embedder renders the scene at. The engine's scenes are authored in CSS
    /// px (layout, text, hit-testing all share that unit); the embedder scales
    /// the scene by `dpr` when rendering it into the device-sized target.
    /// `dpr` also feeds `@media` resolution (e.g. `-webkit-device-pixel-ratio`).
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

    /// Load `img src` and `background-image: url()` images through the
    /// embedder asset loader when not already registered.
    fn auto_load_images(&mut self) {
        if self.asset_loader.is_none() {
            return;
        }
        let mut wanted: Vec<String> = Vec::new();
        for el in self.dom.descendants(self.dom.document) {
            if self.dom.node(el).tag() == "img" {
                if let Some(src) = self.dom.node(el).element().and_then(|e| e.attr("src")) {
                    if !src.is_empty() && !self.images.contains_key(src) {
                        wanted.push(src.to_string());
                    }
                }
            }
        }
        // Also collect url() layers from current author sheets.
        for s in &self.sheets {
            crate::css::walk_rules(&s.sheet.rules, &mut |r| {
                if let crate::css::Rule::Style(sr) = r {
                    for d in &sr.decls {
                        if matches!(
                            d.prop,
                            crate::css::PropertyId::Background
                                | crate::css::PropertyId::BackgroundImage
                        ) {
                            if let Some(u) = crate::decl::extract_url(&d.raw) {
                                if !u.is_empty() && !self.images.contains_key(&u) {
                                    wanted.push(u);
                                }
                            }
                        }
                    }
                }
            });
        }
        wanted.retain(|u| !self.images.contains_key(u));
        wanted.sort();
        wanted.dedup();
        for url in wanted {
            let bytes = self.asset_loader.as_ref().and_then(|l| l(&url));
            if let Some(bytes) = bytes {
                self.register_image(&url, &bytes);
            }
        }
    }

    // -- the restyle chokepoint --------------------------------------------

    fn media_env(&self) -> MediaEnv {
        MediaEnv {
            width: self.viewport.0,
            height: self.viewport.1,
            dark: self.dark,
            reduced_motion: self.reduced_motion,
            dpr: self.dpr,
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
            dpr: self.dpr,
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
            // animation-play-state transitions: freeze/resume running anims.
            self.sync_play_state(node, &new_style);
        }

        self.pseudo_styles = out.pseudos;
        self.dirty_layout = true;
        self.dirty_style = false;
    }

    /// Freeze running animations when `animation-play-state` becomes paused
    /// and resume (preserving elapsed time) when it becomes running again.
    fn sync_play_state(&mut self, node: NodeId, style: &ComputedStyle) {
        let specs: HashMap<&str, &crate::decl::AnimationSpec> = style
            .animations
            .iter()
            .map(|s| (s.name.as_str(), s))
            .collect();
        let now = self.now;
        for (n, a) in self.timeline.anims.iter_mut() {
            if *n != node {
                continue;
            }
            let Some(spec) = specs.get(a.spec.name.as_str()) else {
                continue;
            };
            match (spec.play_state, a.paused_at) {
                (crate::decl::AnimPlayState::Paused, None) => {
                    a.paused_at = Some(now);
                }
                (crate::decl::AnimPlayState::Running, Some(paused_at)) => {
                    // Resume: shift start_time so elapsed time is preserved.
                    a.start_time += now - paused_at;
                    a.paused_at = None;
                }
                _ => {}
            }
            a.spec.play_state = spec.play_state;
        }
    }

    /// Effective styles for layout/paint: cascade result + animation overrides.
    pub fn effective_styles(&self) -> HashMap<NodeId, ComputedStyle> {
        let mut out = self.styles.clone();
        for (node, a) in &self.timeline.anims {
            if let Some(style) = out.get_mut(node) {
                for prop in animated_props(a) {
                    if let Some(v) = self.timeline.anim_value(
                        a,
                        &prop,
                        self.now,
                        Some(self.styles.get(node).unwrap_or(style)),
                    ) {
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
        let prev_now = self.now;
        self.now = now;
        if self.dirty_style {
            self.restyle();
        }
        let animating = self.timeline.tick(now);
        // Compositor split: transform/translate/rotate/scale/opacity
        // animations are applied at paint time (effective_styles) and do
        // NOT require relayout; everything else animates on the main thread
        // with per-frame layout.
        if animating && !self.timeline.compositor_only() {
            self.dirty_layout = true;
        }
        // A layout-affecting animation that FINISHED within this tick's
        // interval must trigger one final relayout — otherwise the layout
        // keeps the animation's first-frame geometry when the embedder's
        // frames are sparse (the demo progress bar froze at its 4% from-frame
        // on the render harness; a browser pumps frames through the end).
        if self
            .timeline
            .finished_layout_anim_between(prev_now.min(now), now)
        {
            self.dirty_layout = true;
        }
        let paint_dirty = std::mem::take(&mut self.dirty_paint);
        self.dirty_layout || animating || paint_dirty
    }

    /// Whether the document has pending work at its last-ticked clock: dirty
    /// flags or in-flight animation. Embedders use this to choose between
    /// pumping at frame rate and blocking on input events (see `next_wake`).
    pub fn is_busy(&self) -> bool {
        self.dirty_style
            || self.dirty_layout
            || self.dirty_paint
            || !self.timeline.transitions.is_empty()
            || self
                .timeline
                .anims
                .iter()
                .any(|(_, a)| AnimationTimeline::anim_in_flight(a, self.now))
    }

    /// Like `is_busy`, evaluated at an explicit clock. Embedders whose loops
    /// block on events between ticks must pass the CURRENT time: after a
    /// blocking wait the last-ticked clock is stale, and animations that have
    /// since come into flight would read as "idle" — the loop would then
    /// block until the animation's END, freezing it until it jumped to its
    /// final frame.
    pub fn is_busy_at(&self, now: f64) -> bool {
        self.dirty_style
            || self.dirty_layout
            || self.dirty_paint
            || !self.timeline.transitions.is_empty()
            || self
                .timeline
                .anims
                .iter()
                .any(|(_, a)| AnimationTimeline::anim_in_flight(a, now))
    }

    /// Earliest future clock time at which the document will need a tick
    /// (delayed animations starting etc.). `None` = fully idle; an embedder
    /// with an idle document can block on input/lifecycle events and wake on
    /// this schedule instead of spinning.
    pub fn next_wake(&self, now: f64) -> Option<f64> {
        self.timeline.next_wake(now)
    }

    pub fn is_animating(&self) -> bool {
        !self.timeline.transitions.is_empty()
            || self
                .timeline
                .anims
                .iter()
                .any(|(_, a)| AnimationTimeline::anim_in_flight(a, self.now))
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
            pseudo_styles: &self.pseudo_styles,
            text: &mut self.text,
            viewport_w: self.viewport.0,
            viewport_h: self.viewport.1,
            image_sizes: &image_sizes,
            details_open: &self.details_open,
        };
        let mut result = layout::layout_document(&mut cx);
        // List markers: bullets / decimal numbers for <li> items.
        let mut li_items: Vec<(NodeId, usize)> = Vec::new();
        for el in self.dom.descendants(self.dom.document) {
            if self.dom.node(el).tag() == "li" {
                let parent = self.dom.parent(el);
                let ptag = parent.map(|p| self.dom.node(p).tag()).unwrap_or("");
                if ptag == "ul" || ptag == "ol" {
                    let idx = self
                        .dom
                        .element_children(parent.unwrap())
                        .filter(|c| self.dom.node(*c).tag() == "li")
                        .position(|c| c == el)
                        .unwrap_or(0);
                    li_items.push((el, idx));
                }
            }
        }
        for (li, idx) in li_items {
            let ls = self
                .styles
                .get(&self.dom.parent(li).unwrap_or(li))
                .map(|s| s.list_style)
                .unwrap_or(crate::values::ListStyle::Disc);
            if ls == crate::values::ListStyle::None {
                continue;
            }
            let Some(geom) = result.geometry.get(&li).copied() else {
                continue;
            };
            let style = self.styles.get(&li).cloned().unwrap_or_default();
            let marker = match ls {
                crate::values::ListStyle::Decimal => format!("{}.", idx + 1),
                crate::values::ListStyle::Circle => "◦".to_string(),
                crate::values::ListStyle::Square => "▪".to_string(),
                _ => "•".to_string(),
            };
            let mlayout = self.text.build_layout(&marker, &style, 1.0, None);
            let mw = mlayout.width();
            let pos = (
                (geom.x - mw - style.font_size * 0.35).max(0.0),
                geom.y
                    + style.padding[0].resolve(geom.w)
                    + ((style.line_height_px() - style.font_size * 1.2) / 2.0).max(0.0),
            );
            result.paragraphs.push(ParagraphPaint {
                owner: li,
                layout: mlayout,
                pos,
                clamp: 0,
                pseudo: None,
            });
        }
        // Form-control text layouts: values (or placeholders) for text-like
        // inputs/textarea and select labels. Built with the real font context.
        let geo: Vec<(NodeId, (f32, f32, f32, f32))> = result
            .geometry
            .iter()
            .map(|(n, g)| (*n, (g.x, g.y, g.w, g.h)))
            .collect();
        for (node, (_x, _y, w, _h)) in geo {
            let tag = self.dom.node(node).tag();
            if tag != "input" && tag != "textarea" && tag != "select" {
                continue;
            }
            let ty = self
                .dom
                .node(node)
                .element()
                .and_then(|e| e.attr("type"))
                .unwrap_or(if tag == "input" { "text" } else { "" })
                .to_ascii_lowercase();
            let is_text_like = tag == "textarea"
                || tag == "select"
                || matches!(
                    ty.as_str(),
                    "" | "text" | "password" | "email" | "search" | "tel" | "url" | "number"
                );
            if !is_text_like {
                continue;
            }
            let Some(style) = self.styles.get(&node).cloned() else {
                continue;
            };
            let value = self.values.get(&node).cloned().unwrap_or_default();
            let content_w =
                (w - style.padding[3].resolve(w) - style.padding[1].resolve(w)).max(8.0);
            let layout = if value.is_empty() && tag == "input" {
                let ph = self
                    .dom
                    .node(node)
                    .element()
                    .and_then(|e| e.attr("placeholder"))
                    .unwrap_or("");
                if ph.is_empty() {
                    continue;
                }
                let ph_style = self
                    .pseudo_styles
                    .get(&(node, Pseudo::Placeholder))
                    .cloned()
                    .unwrap_or_else(|| {
                        let mut s = style.clone();
                        s.color = peniko::Color::from_rgba8(0x9c, 0xa3, 0xaf, 0xff);
                        s
                    });
                self.text.build_layout(ph, &ph_style, 1.0, Some(content_w))
            } else {
                self.text.build_layout(&value, &style, 1.0, Some(content_w))
            };
            result.control_text.insert(node, layout);
        }
        self.layout = Some(result);
        self.dirty_layout = false;
    }

    /// Read-only view of the last layout (debugging tools).
    pub fn render_debug_layout(&self) -> &crate::layout::LayoutResult {
        self.layout.as_ref().expect("layout (call render first)")
    }

    /// Computed pseudo-element styles (debugging tools).
    pub fn pseudo_style_of(
        &self,
        node: NodeId,
        pseudo: crate::css::Pseudo,
    ) -> Option<&crate::style::ComputedStyle> {
        self.pseudo_styles.get(&(node, pseudo))
    }

    /// Render the current frame into a Vello scene. Records hit boxes.
    pub fn render(&mut self, scene: &mut vello::Scene) {
        self.ensure_layout();
        let styles_map = self.effective_styles();
        let focus = self.states.iter().find(|(_, s)| s.focus).map(|(n, _)| *n);
        let layout = self.layout.as_ref().unwrap();
        let cx = PaintCx {
            dom: &self.dom,
            styles: &styles_map,
            pseudo_styles: &self.pseudo_styles,
            layout,
            images: &self.images,
            scroll_offsets: &self.scroll_offsets,
            viewport: self.viewport,
            values: &self.values,
            states: &self.states,
            focus,
            now: self.now,
        };
        let mut hit = Vec::new();
        paint(&cx, scene, &mut hit);
        // Select popup overlay paints above everything.
        if let Some(popup) = &self.popup {
            let selected = self.dom.element_children(popup.select).find(|c| {
                let label = self
                    .dom
                    .node(*c)
                    .element()
                    .and_then(|e| e.attr("value"))
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| self.dom.text_content(*c).trim().to_string());
                self.values.get(&popup.select) == Some(&label)
            });
            paint_popup(&cx, scene, popup, selected, &mut hit);
        }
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

    /// The pointer left the window / a finger lifted: clear the `:hover`
    /// chain. Touch devices have no persistent hover — without this, the
    /// last-touched element stayed "hovered" forever after a tap.
    pub fn pointer_leave(&mut self) -> bool {
        self.update_hover(None);
        self.last_hover = None;
        self.dirty_style
    }

    pub fn pointer_down(&mut self, x: f32, y: f32) {
        if let Some(t) = self.hit_test(x, y) {
            let mut chain: Vec<NodeId> = vec![t];
            for a in self.dom.ancestors(t) {
                chain.push(a);
            }
            // Only dirty the document when the :active chain actually changes —
            // a press on an already-inactive non-interactive element paints
            // nothing new, and the embedder should stay idle after it.
            let mut changed = false;
            for (&n, st) in self.states.iter_mut() {
                let should = chain.contains(&n);
                if st.active != should {
                    st.active = should;
                    changed = true;
                }
            }
            if changed {
                self.last_active = Some(t);
                self.dirty_style = true;
            }
        }
    }

    /// Mouse released. Returns resulting click events (target node etc.).
    pub fn pointer_up(&mut self, x: f32, y: f32) -> Vec<UiEvent> {
        let mut events = Vec::new();
        let mut was_active = false;
        for st in self.states.values_mut() {
            if st.active {
                st.active = false;
                was_active = true;
            }
        }
        let hit = self.hit_test(x, y);

        // Open select popup: an option click selects it; a click elsewhere closes.
        if let Some(popup) = self.popup.take() {
            if let Some(t) = hit {
                if popup.options.iter().any(|(n, _, _)| *n == t) {
                    let label = self
                        .dom
                        .node(t)
                        .element()
                        .and_then(|e| e.attr("value"))
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| self.dom.text_content(t).trim().to_string());
                    self.values.insert(popup.select, label.clone());
                    self.dirty_style = true;
                    let value = self.values.get(&popup.select).cloned();
                    self.dispatch_event(
                        EventKind::Change {
                            value: value.unwrap_or_default(),
                        },
                        popup.select,
                    );
                    return events;
                }
            }
            self.dirty_style = true;
            return events;
        }

        if let Some(t) = hit {
            // Click: focus + toggle controls. Focus moved *by pointer* does not
            // match :focus-visible (browser behavior), and re-tapping the
            // already-focused node must not dirty the document.
            if self.focus_node() != Some(t) {
                self.set_focus_inner(t, false);
            }
            let tag = self.dom.node(t).tag().to_string();
            // A tap anywhere inside a <label> toggles the label's input —
            // the common `<label><input style="display:none">…` pattern has
            // no hit box on the input itself (hidden nodes never get one),
            // so the click has to be forwarded from whatever was hit. The
            // input's own hit path below is skipped for it (no double toggle).
            if tag != "input" {
                if let Some(input) = self.label_input_for(t) {
                    let ity = self
                        .dom
                        .node(input)
                        .element()
                        .and_then(|e| e.attr("type"))
                        .unwrap_or("text")
                        .to_ascii_lowercase();
                    match ity.as_str() {
                        "checkbox" => {
                            let st = self.states.entry(input).or_default();
                            st.checked = !st.checked;
                            self.dirty_style = true;
                        }
                        "radio" => {
                            for (&n, st) in self.states.iter_mut() {
                                let is_same_group = self.dom.node(n).element().and_then(|e| {
                                    e.attr("type").map(|t| t.eq_ignore_ascii_case("radio"))
                                }) == Some(true)
                                    && self.dom.node(n).element().and_then(|e| e.attr("name"))
                                        == self
                                            .dom
                                            .node(input)
                                            .element()
                                            .and_then(|e| e.attr("name"));
                                if n == input && is_same_group {
                                    st.checked = true;
                                } else if is_same_group {
                                    st.checked = false;
                                }
                            }
                            self.dirty_style = true;
                        }
                        _ => {}
                    }
                }
            }
            // <summary> toggles its <details>.
            if tag == "summary" {
                if let Some(details) = self
                    .dom
                    .ancestors(t)
                    .find(|a| self.dom.node(*a).tag() == "details")
                {
                    if !self.details_open.remove(&details) {
                        self.details_open.insert(details);
                    }
                    self.dirty_layout = true;
                    self.dirty_style = true;
                }
            }
            // <select> opens the option popup.
            if tag == "select" {
                self.open_select_popup(t);
                return events;
            }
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
                let value = self.values.get(&t).cloned();
                events.push(UiEvent::Click {
                    node: t,
                    tag: tag.clone(),
                    id: e.and_then(|el| el.id()).map(|s| s.to_string()),
                    classes: e
                        .map(|el| el.class_list().map(|s| s.to_string()).collect())
                        .unwrap_or_default(),
                    value: value.clone(),
                    x,
                    y,
                });
                self.dispatch_event(EventKind::Click { x, y, value }, t);
            }
        }
        if was_active {
            // :active cleared — repaint only if something showed it.
            self.dirty_style = true;
        }
        events
    }

    /// The form control a label forwards its clicks to: the first input
    /// descendant of the label, or the `for=`-referenced element when ids are
    /// wired that way.
    fn label_input_for(&self, label: NodeId) -> Option<NodeId> {
        if self.dom.node(label).tag() != "label" {
            // Inside a label? Walk up to it.
            let anc = self
                .dom
                .ancestors(label)
                .find(|a| self.dom.node(*a).tag() == "label")?;
            return self.label_input_for(anc);
        }
        if let Some(for_id) = self.dom.node(label).element().and_then(|e| e.attr("for")) {
            let target = self.dom.descendants(self.dom.document).find(|n| {
                self.dom
                    .node(*n)
                    .element()
                    .and_then(|e| e.id())
                    .map(|i| i == for_id)
                    .unwrap_or(false)
            });
            if target.is_some() {
                return target;
            }
        }
        self.dom
            .descendants(label)
            .find(|n| self.dom.node(*n).tag() == "input")
    }

    fn open_select_popup(&mut self, select: NodeId) {
        let Some(geom) = self
            .layout
            .as_ref()
            .and_then(|l| l.geometry.get(&select))
            .copied()
        else {
            return;
        };
        let options: Vec<(NodeId, String, crate::text::TextLayout)> = {
            let select_style = self.styles.get(&select).cloned().unwrap_or_default();
            let mut out = Vec::new();
            for o in self
                .dom
                .element_children(select)
                .filter(|c| self.dom.node(*c).tag() == "option")
            {
                let label = self
                    .dom
                    .node(o)
                    .element()
                    .and_then(|e| e.attr("value"))
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| self.dom.text_content(o).trim().to_string());
                let layout = self.text.build_layout(
                    &label,
                    &select_style,
                    1.0,
                    Some((geom.w - 24.0).max(40.0)),
                );
                out.push((o, label, layout));
            }
            out
        };
        if options.is_empty() {
            return;
        }
        let row_h = 28.0;
        let height = (options.len() as f64 * row_h).min(self.viewport.1 as f64 * 0.6);
        let width = (geom.w as f64).max(120.0);
        let x = (geom.x as f64).clamp(0.0, ((self.viewport.0 as f64) - width).max(0.0));
        let y = ((geom.y + geom.h) as f64).min(((self.viewport.1 as f64) - height).max(0.0));
        self.popup = Some(PopupState {
            select,
            options,
            box_rect: kurbo::Rect::new(x, y, x + width, y + height),
        });
        self.dirty_layout = true;
    }

    /// Dispatch `kind` through capture → target → bubble phases.
    fn dispatch_event(&mut self, kind: EventKind, target: NodeId) {
        if self.event_handler.is_none() {
            return;
        }
        // Path: root element down to target.
        let mut path: Vec<NodeId> = vec![target];
        for a in self.dom.ancestors(target) {
            if a != self.dom.document {
                path.push(a);
            }
        }
        path.reverse(); // root ... target
        let mut event = Event {
            kind,
            target,
            current_target: target,
            phase: EventPhase::Target,
            stop: false,
        };
        let handler = self.event_handler.as_mut().unwrap();
        // Capture: root → before target.
        event.phase = EventPhase::Capture;
        for &n in &path[..path.len().saturating_sub(1)] {
            event.current_target = n;
            handler(&mut event);
            if event.stop {
                return;
            }
        }
        // Target.
        event.phase = EventPhase::Target;
        event.current_target = target;
        handler(&mut event);
        if event.stop {
            return;
        }
        // Bubble: target → root.
        event.phase = EventPhase::Bubble;
        for &n in path[..path.len().saturating_sub(1)].iter().rev() {
            event.current_target = n;
            handler(&mut event);
            if event.stop {
                return;
            }
        }
    }

    /// Register an embedder event handler receiving capture/bubble dispatch.
    pub fn set_event_handler(&mut self, handler: impl FnMut(&mut Event) + 'static) {
        self.event_handler = Some(Box::new(handler));
    }

    // -- DOM mutation API ---------------------------------------------------

    /// Set an attribute and refresh derived state (`checked`, `disabled`,
    /// `placeholder`). Marks style/layout dirty.
    pub fn set_attribute(&mut self, node: NodeId, name: &str, value: &str) {
        let name = name.to_ascii_lowercase();
        if let Some(el) = self.dom.node_mut(node).element_mut() {
            if let Some(a) = el.attrs.iter_mut().find(|(k, _)| *k == name) {
                a.1 = value.to_string();
            } else {
                el.attrs.push((name.clone(), value.to_string()));
            }
        } else {
            return;
        }
        match name.as_str() {
            "checked" => {
                let st = self.states.entry(node).or_default();
                st.checked = true;
            }
            "disabled" => {
                let st = self.states.entry(node).or_default();
                st.disabled = true;
            }
            "value" => {
                self.values.insert(node, value.to_string());
            }
            _ => {}
        }
        self.dirty_style = true;
        self.dirty_layout = true;
    }

    /// Remove an attribute.
    pub fn remove_attribute(&mut self, node: NodeId, name: &str) {
        let name = name.to_ascii_lowercase();
        if let Some(el) = self.dom.node_mut(node).element_mut() {
            el.attrs.retain(|(k, _)| *k != name);
        }
        match name.as_str() {
            "checked" => {
                if let Some(st) = self.states.get_mut(&node) {
                    st.checked = false;
                }
            }
            "disabled" => {
                if let Some(st) = self.states.get_mut(&node) {
                    st.disabled = false;
                }
            }
            "value" => {
                self.values.remove(&node);
            }
            _ => {}
        }
        self.dirty_style = true;
        self.dirty_layout = true;
    }

    fn class_list_of(&self, node: NodeId) -> Vec<String> {
        self.dom
            .node(node)
            .element()
            .and_then(|e| e.attr("class"))
            .map(|s| s.split_ascii_whitespace().map(String::from).collect())
            .unwrap_or_default()
    }

    /// Add one class to the element's class list.
    pub fn add_class(&mut self, node: NodeId, class: &str) {
        let mut list = self.class_list_of(node);
        if list.iter().any(|c| c == class) {
            return;
        }
        list.push(class.to_string());
        self.set_attribute(node, "class", &list.join(" "));
    }

    /// Remove one class from the element's class list.
    pub fn remove_class(&mut self, node: NodeId, class: &str) {
        let list: Vec<String> = self
            .class_list_of(node)
            .into_iter()
            .filter(|c| c != class)
            .collect();
        self.set_attribute(node, "class", &list.join(" "));
    }

    /// Toggle a class; returns the new state.
    pub fn toggle_class(&mut self, node: NodeId, class: &str) -> bool {
        let has = self.class_list_of(node).iter().any(|c| c == class);
        if has {
            self.remove_class(node, class);
        } else {
            self.add_class(node, class);
        }
        !has
    }

    /// Replace the element's child text content.
    pub fn set_text_content(&mut self, node: NodeId, text: &str) {
        // Detach existing children, then append a single text node.
        let kids: Vec<NodeId> = self.dom.children(node).collect();
        for k in kids {
            self.dom.remove_from_parent(k);
        }
        let t = self.dom.alloc(crate::dom::NodeData::Text(text.to_string()));
        self.dom.append_child(node, t);
        self.dirty_style = true;
        self.dirty_layout = true;
    }

    pub fn set_focus(&mut self, node: NodeId) {
        self.set_focus_inner(node, true);
    }

    /// Shared focus setter; `focus_visible` distinguishes keyboard-driven
    /// focus (rings allowed) from pointer taps (browsers don't match
    /// `:focus-visible` there). Only dirties on an actual state change.
    fn set_focus_inner(&mut self, node: NodeId, focus_visible: bool) {
        let mut changed = false;
        for (n, st) in self.states.iter_mut() {
            let want_focus = *n == node;
            let want_visible = want_focus && focus_visible;
            if st.focus != want_focus {
                st.focus = want_focus;
                changed = true;
            }
            if st.focus_visible != want_visible {
                st.focus_visible = want_visible;
                changed = true;
            }
        }
        if changed {
            self.dirty_style = true;
        }
    }

    pub fn clear_focus(&mut self) {
        let mut changed = false;
        for st in self.states.values_mut() {
            if st.focus {
                st.focus = false;
                changed = true;
            }
            if st.focus_visible {
                st.focus_visible = false;
                changed = true;
            }
        }
        if changed {
            self.dirty_style = true;
        }
    }

    /// Wheel/trackpad/touch-drag scroll at (x, y) by (dx, dy) in px. Positive
    /// dy scrolls the content up (scrollTop grows), matching browsers. The
    /// innermost scrollable container under (x, y) wins; the page root (which
    /// scrolls as a page despite `overflow: visible`) is the last candidate.
    pub fn scroll(&mut self, x: f32, y: f32, dx: f32, dy: f32) -> bool {
        let root = self
            .dom
            .element_children(self.dom.document)
            .next()
            .unwrap_or(self.dom.document);
        let mut target = self.hit_test(x, y);
        // Walk up from the hit to find the innermost scrollable.
        loop {
            let Some(t) = target else {
                break;
            };
            let is_root = t == root;
            let scrollable = is_root
                || self
                    .styles
                    .get(&t)
                    .map(|s| {
                        matches!(
                            s.overflow_x,
                            crate::style::Overflow::Scroll | crate::style::Overflow::Auto
                        ) || matches!(
                            s.overflow_y,
                            crate::style::Overflow::Scroll | crate::style::Overflow::Auto
                        )
                    })
                    .unwrap_or(false);
            if scrollable {
                return self.scroll_node(t, dx, dy);
            }
            target = self.dom.parent(t);
        }
        false
    }

    /// Scroll the page root (dx, dy).
    pub fn scroll_root(&mut self, dx: f32, dy: f32) -> bool {
        let root = self
            .dom
            .element_children(self.dom.document)
            .next()
            .unwrap_or(self.dom.document);
        self.scroll_node(root, dx, dy)
    }

    fn scroll_node(&mut self, node: NodeId, dx: f32, dy: f32) -> bool {
        let is_root = {
            let root = self
                .dom
                .element_children(self.dom.document)
                .next()
                .unwrap_or(self.dom.document);
            node == root
        };
        let (content_w, content_h) = if is_root {
            self.layout
                .as_ref()
                .map(|l| (l.root_content_width, l.root_content_height))
                .unwrap_or((0.0, 0.0))
        } else {
            self.layout
                .as_ref()
                .and_then(|l| l.scroll_content.get(&node))
                .copied()
                .unwrap_or((0.0, 0.0))
        };
        // The scrollport the content moves within: an inner scroller's border
        // box, but for the page root it is the VIEWPORT — the root element's
        // laid-out box spans the whole document, so clamping against it
        // allowed only (scrollable overflow − document height) of scroll
        // (~172px on a 1432px phone page: the page refused to scroll).
        let (box_w, box_h) = if is_root {
            (self.viewport.0, self.viewport.1)
        } else {
            self.layout
                .as_ref()
                .and_then(|l| l.geometry.get(&node))
                .map(|g| (g.w, g.h))
                .unwrap_or((0.0, 0.0))
        };
        let max_y = (content_h - box_h).max(0.0);
        let max_x = (content_w - box_w).max(0.0);
        let cur = self.scroll_offsets.entry(node).or_insert((0.0, 0.0));
        let old = (cur.0, cur.1);
        cur.1 = (cur.1 + dy).clamp(0.0, max_y);
        cur.0 = (cur.0 + dx).clamp(0.0, max_x);
        let moved = (cur.0, cur.1) != old;
        if moved {
            // Scroll changes pixels only — repaint, no restyle/relayout.
            self.dirty_paint = true;
        }
        moved
    }

    /// Dev helper: current scroll offset of a node (the root, typically).
    pub fn scroll_offset_of(&self, node: NodeId) -> (f32, f32) {
        self.scroll_offsets
            .get(&node)
            .copied()
            .unwrap_or((0.0, 0.0))
    }

    /// The root element's node id (debug helpers).
    pub fn root_node(&self) -> NodeId {
        self.dom
            .element_children(self.dom.document)
            .next()
            .unwrap_or(self.dom.document)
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
        let value = entry.clone();
        self.dispatch_event(EventKind::Input { value }, f);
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
        let value = self.values.get(&f).cloned().unwrap_or_default();
        self.dispatch_event(EventKind::Input { value }, f);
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

    /// The CSS cursor of the hovered element chain (for the SDL backend).
    pub fn hover_cursor(&self) -> crate::style::Cursor {
        let hovered: Vec<NodeId> = self
            .states
            .iter()
            .filter(|(_, s)| s.hover)
            .map(|(n, _)| *n)
            .collect();
        for n in hovered {
            if let Some(style) = self.styles.get(&n) {
                return style.cursor;
            }
        }
        crate::style::Cursor::Default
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

/// Resolve `@import` rules synchronously through the embedder asset loader
/// (depth-limited, cycle-safe).
fn resolve_imports(
    rules: Vec<crate::css::Rule>,
    loader: &Option<Box<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>>,
    out: &mut Vec<crate::css::Rule>,
    depth: u32,
) {
    for r in rules {
        match r {
            crate::css::Rule::Import(url) if depth < 5 => {
                if let Some(load) = loader {
                    if let Some(bytes) = load(&url) {
                        let text = String::from_utf8_lossy(&bytes).to_string();
                        let imported = parse_stylesheet(&text, 0);
                        resolve_imports(imported.rules, loader, out, depth + 1);
                    }
                }
                // Unresolvable import: dropped per spec (embedder-provided only).
            }
            other => out.push(other),
        }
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
