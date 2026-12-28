//! Computed styles + cascade. The cascade is the single restyle chokepoint:
//! every source of style change funnels through `compute_styles`, and the
//! engine diffs old vs new to drive transitions (spec before/after-change rules).

use crate::css::{
    MediaConstraint, MediaFeatureKind, MediaQuery, MediaValue, Origin, PropertyId, Pseudo, Rule,
    Stylesheet,
};
use crate::decl::{parse_declaration, substitute_vars, AnimationSpec, ParsedValue, ValueEnv};
use crate::dom::{Dom, NodeId};
use crate::values::*;
use selectors::context::{
    MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags, SelectorCaches,
};
use selectors::matching::matches_selector;
use selectors::parser::SelectorList;
use selectors::Element as SelElement;
use std::collections::HashMap;

// ---------------------------------------------------------------------------
// Enumerated values (subset)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Display {
    Block,
    Inline,
    InlineBlock,
    Flex,
    InlineFlex,
    Grid,
    InlineGrid,
    None,
    Contents,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Position {
    Static,
    Relative,
    Absolute,
    Fixed,
    Sticky,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overflow {
    Visible,
    Hidden,
    Scroll,
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Start,
    Left,
    Center,
    Right,
    Justify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhiteSpace {
    Normal,
    Nowrap,
    Pre,
    PreWrap,
    PreLine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextTransform {
    None,
    Uppercase,
    Lowercase,
    Capitalize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectFit {
    Fill,
    Contain,
    Cover,
    None,
    ScaleDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cursor {
    Default,
    Pointer,
    Text,
    Grab,
    Grabbing,
    NotAllowed,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlexDirection {
    Row,
    RowReverse,
    Column,
    ColumnReverse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlignKeyword {
    Start,
    End,
    Center,
    Stretch,
    Baseline,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlexWrap {
    NoWrap,
    Wrap,
    WrapReverse,
}

/// User-action + control state per element (drives :hover/:active/etc).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ElementState {
    pub hover: bool,
    pub active: bool,
    pub focus: bool,
    pub focus_visible: bool,
    pub focus_within: bool,
    pub checked: bool,
    pub disabled: bool,
    pub placeholder_shown: bool,
}

impl ElementState {
    pub fn matches(&self, pc: &crate::css::PseudoClass) -> bool {
        use crate::css::PseudoClass::*;
        match pc {
            Hover => self.hover,
            Active => self.active,
            Focus => self.focus,
            FocusVisible => self.focus_visible,
            FocusWithin => self.focus_within,
            Checked => self.checked,
            Disabled => self.disabled,
            Enabled => !self.disabled,
            ReadOnly => true,
            PlaceholderShown => self.placeholder_shown,
        }
    }
}

// ---------------------------------------------------------------------------
// Computed style
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct ComputedStyle {
    pub display: Display,
    pub position: Position,
    pub z_index: i32,
    pub inset: [Length; 4],
    pub margin: [Length; 4],
    pub padding: [LenPct; 4],
    pub border_width: [f32; 4],
    pub border_color: [Color; 4],
    pub radius: [LenPct; 4],
    pub width: Length,
    pub height: Length,
    pub min_width: Length,
    pub min_height: Length,
    pub max_width: Length,
    pub max_height: Length,
    pub aspect_ratio: Option<f32>,
    pub background: Vec<BackgroundLayer>,
    pub shadows: Vec<Shadow>,
    pub opacity: f32,
    pub overflow_x: Overflow,
    pub overflow_y: Overflow,
    pub transform: TransformList,
    pub transform_origin: [LenPct; 2],
    pub filters: Vec<FilterFn>,
    pub backdrop_filters: Vec<FilterFn>,
    pub clip_path: Option<ClipPath>,
    // text
    pub color: Color,
    pub font_family: Vec<String>,
    pub font_size: f32,
    pub font_weight: f32,
    pub font_style_italic: bool,
    pub font_features: Vec<String>,
    pub tabular_nums: bool,
    pub line_height: LineHeight,
    pub letter_spacing: f32,
    pub word_spacing: f32,
    pub text_align: TextAlign,
    pub text_transform: TextTransform,
    pub white_space: WhiteSpace,
    pub overflow_wrap_break: bool,
    pub text_overflow_ellipsis: bool,
    pub line_clamp: u32,
    pub underline: bool,
    pub underline_color: Color,
    pub text_shadows: Vec<Shadow>,
    // flex
    pub flex_direction: FlexDirection,
    pub flex_wrap: FlexWrap,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_basis: Length,
    pub justify_content: AlignKeyword,
    pub align_items: AlignKeyword,
    pub align_self: Option<AlignKeyword>,
    pub align_content: AlignKeyword,
    pub row_gap: Length,
    pub column_gap: Length,
    // grid
    pub grid_template_columns: Option<crate::decl::GridTemplate>,
    pub grid_template_rows: Option<crate::decl::GridTemplate>,
    pub grid_auto_flow_row: bool,
    pub grid_col: crate::decl::GridLine,
    pub grid_row: crate::decl::GridLine,
    // misc
    pub object_fit: ObjectFit,
    pub visibility_hidden: bool,
    pub pointer_events_none: bool,
    pub cursor: Cursor,
    pub content: Option<String>,
    pub transition: TransitionCascade,
    pub animations: Vec<AnimationSpec>,
    pub box_sizing_border: bool,
    pub appearance_none: bool,
    pub accent_color: Option<Color>,
    /// Flex/grid `order`.
    pub order: i32,
    /// Custom properties (var() sources), inherited down the tree.
    pub custom_properties: HashMap<String, String>,
}

/// Transition longhands after cascade.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TransitionCascade {
    pub props: Vec<String>,
    pub durations: Vec<f32>,
    pub easings: Vec<Easing>,
    pub delays: Vec<f32>,
}

impl TransitionCascade {
    /// (duration, easing, delay) for a property name ("all" matches everything).
    pub fn for_prop(&self, prop: &str) -> Option<(f32, Easing, f32)> {
        let i = self
            .props
            .iter()
            .position(|p| p.eq_ignore_ascii_case(prop))
            .or_else(|| {
                self.props
                    .iter()
                    .position(|p| p.eq_ignore_ascii_case("all"))
            })?;
        let n = self.durations.len().max(1);
        Some((
            *self.durations.get(i % n).unwrap_or(&0.0),
            self.easings
                .get(i % self.easings.len().max(1))
                .cloned()
                .unwrap_or(Easing::Ease),
            *self
                .delays
                .get(i % self.delays.len().max(1))
                .unwrap_or(&0.0),
        ))
    }
}

impl Default for ComputedStyle {
    fn default() -> Self {
        ComputedStyle {
            display: Display::Inline,
            position: Position::Static,
            z_index: 0,
            inset: [Length::Auto; 4],
            margin: [Length::Px(0.0); 4],
            padding: [LenPct::Px(0.0); 4],
            border_width: [0.0; 4],
            border_color: [Color::from_rgba8(0, 0, 0, 255); 4],
            radius: [LenPct::Px(0.0); 4],
            width: Length::Auto,
            height: Length::Auto,
            min_width: Length::Auto,
            min_height: Length::Auto,
            max_width: Length::Auto,
            max_height: Length::Auto,
            aspect_ratio: None,
            background: Vec::new(),
            shadows: Vec::new(),
            opacity: 1.0,
            overflow_x: Overflow::Visible,
            overflow_y: Overflow::Visible,
            transform: TransformList::default(),
            transform_origin: [LenPct::Pct(0.5), LenPct::Pct(0.5)],
            filters: Vec::new(),
            backdrop_filters: Vec::new(),
            clip_path: None,
            color: Color::from_rgba8(0, 0, 0, 255),
            font_family: Vec::new(),
            font_size: 16.0,
            font_weight: 400.0,
            font_style_italic: false,
            font_features: Vec::new(),
            tabular_nums: false,
            line_height: LineHeight::Normal,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            text_align: TextAlign::Start,
            text_transform: TextTransform::None,
            white_space: WhiteSpace::Normal,
            overflow_wrap_break: false,
            text_overflow_ellipsis: false,
            line_clamp: 0,
            underline: false,
            underline_color: Color::from_rgba8(0, 0, 0, 255),
            text_shadows: Vec::new(),
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::NoWrap,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: Length::Auto,
            justify_content: AlignKeyword::Start,
            align_items: AlignKeyword::Stretch,
            align_self: None,
            align_content: AlignKeyword::Stretch,
            row_gap: Length::Px(0.0),
            column_gap: Length::Px(0.0),
            grid_template_columns: None,
            grid_template_rows: None,
            grid_auto_flow_row: true,
            grid_col: crate::decl::GridLine::Auto,
            grid_row: crate::decl::GridLine::Auto,
            object_fit: ObjectFit::Fill,
            visibility_hidden: false,
            pointer_events_none: false,
            cursor: Cursor::Default,
            content: None,
            transition: TransitionCascade::default(),
            animations: Vec::new(),
            box_sizing_border: false,
            appearance_none: false,
            accent_color: None,
            order: 0,
            custom_properties: HashMap::new(),
        }
    }
}

impl ComputedStyle {
    /// Start a child's style: parent values for *inherited* properties,
    /// initial values for everything else (per CSS cascading & inheritance).
    pub fn child_from_parent(parent: &ComputedStyle) -> ComputedStyle {
        let mut s = ComputedStyle::default();
        s.color = parent.color;
        s.font_family = parent.font_family.clone();
        s.font_size = parent.font_size;
        s.font_weight = parent.font_weight;
        s.font_style_italic = parent.font_style_italic;
        s.font_features = parent.font_features.clone();
        s.tabular_nums = parent.tabular_nums;
        s.line_height = parent.line_height;
        s.letter_spacing = parent.letter_spacing;
        s.word_spacing = parent.word_spacing;
        s.text_align = parent.text_align;
        s.text_transform = parent.text_transform;
        s.white_space = parent.white_space;
        s.overflow_wrap_break = parent.overflow_wrap_break;
        s.text_shadows = parent.text_shadows.clone();
        s.visibility_hidden = parent.visibility_hidden;
        s.cursor = parent.cursor;
        s.custom_properties = parent.custom_properties.clone();
        s.accent_color = parent.accent_color;
        s
    }

    pub fn is_inherited_prop(prop: &PropertyId) -> bool {
        use PropertyId::*;
        matches!(
            prop,
            Color
                | FontFamily
                | FontSize
                | FontWeight
                | FontStyle
                | FontStretch
                | FontFeatureSettings
                | FontVariantNumeric
                | LineHeight
                | LetterSpacing
                | WordSpacing
                | TextAlign
                | TextTransform
                | WhiteSpace
                | OverflowWrap
                | WordBreak
                | Direction
                | TextShadow
                | TextDecorationColor
                | Cursor
                | ListStyleType
                | Visibility
                | AccentColor
        )
    }

    pub fn line_height_px(&self) -> f32 {
        match self.line_height {
            LineHeight::Normal => self.font_size * 1.2,
            LineHeight::Factor(f) => self.font_size * f,
            LineHeight::Px(v) => v,
        }
    }
}

// ---------------------------------------------------------------------------
// Stylesheets → match candidates (media-filtered, flattened)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Sheet {
    pub origin: Origin,
    pub sheet: Stylesheet,
}

#[derive(Debug, Clone)]
pub struct MatchCandidate {
    pub selectors: SelectorList<crate::css::Selectors>,
    pub specificities: Vec<u32>,
    pub decls: Vec<crate::css::Declaration>,
    pub origin: Origin,
}

#[derive(Debug, Clone, Copy)]
pub struct MediaEnv {
    pub width: f32,
    pub height: f32,
    pub dark: bool,
    pub reduced_motion: bool,
}

pub fn flatten_sheets(sheets: &[Sheet], env: &MediaEnv) -> Vec<MatchCandidate> {
    let mut out = Vec::new();
    for s in sheets {
        let mut rules = Vec::new();
        collect_rules(&s.sheet.rules, env, &mut rules);
        for rule in rules {
            if let Rule::Style(sr) = rule {
                out.push(MatchCandidate {
                    selectors: sr.selectors.clone(),
                    specificities: sr.specificities.clone(),
                    decls: sr.decls.clone(),
                    origin: s.origin,
                });
            }
        }
    }
    out
}

fn collect_rules(rules: &[Rule], env: &MediaEnv, out: &mut Vec<Rule>) {
    for r in rules {
        match r {
            Rule::Media(mr) => {
                if media_matches(&mr.queries, env) {
                    collect_rules(&mr.rules, env, out);
                }
            }
            Rule::Group(inner) => collect_rules(inner, env, out),
            other => out.push(other.clone()),
        }
    }
}

pub fn media_matches(queries: &[MediaQuery], env: &MediaEnv) -> bool {
    if queries.is_empty() {
        return true;
    }
    queries.iter().any(|q| {
        let m = media_query_matches(q, env);
        if q.not {
            !m
        } else {
            m
        }
    })
}

fn media_query_matches(q: &MediaQuery, env: &MediaEnv) -> bool {
    let constraint = match q.constraint {
        Some(ref c) => c,
        None => return true, // presence-only: feature supported
    };
    let value = match constraint {
        MediaConstraint::Min(v) | MediaConstraint::Max(v) | MediaConstraint::Exact(v) => v,
    };
    match (q.feature, value) {
        (MediaFeatureKind::Width, MediaValue::Length(Length::Px(px))) => match constraint {
            MediaConstraint::Min(_) => env.width >= *px,
            MediaConstraint::Max(_) => env.width <= *px,
            MediaConstraint::Exact(_) => env.width == *px,
        },
        (MediaFeatureKind::Height, MediaValue::Length(Length::Px(px))) => match constraint {
            MediaConstraint::Min(_) => env.height >= *px,
            MediaConstraint::Max(_) => env.height <= *px,
            MediaConstraint::Exact(_) => env.height == *px,
        },
        (MediaFeatureKind::ColorScheme, MediaValue::Keyword(k)) => match k.as_str() {
            "dark" => env.dark,
            "light" => !env.dark,
            _ => false,
        },
        (MediaFeatureKind::ReducedMotion, MediaValue::Keyword(k)) => match k.as_str() {
            "reduce" => env.reduced_motion,
            "no-preference" => !env.reduced_motion,
            _ => false,
        },
        (MediaFeatureKind::Orientation, MediaValue::Keyword(k)) => match k.as_str() {
            "portrait" => env.height >= env.width,
            "landscape" => env.width > env.height,
            _ => false,
        },
        (MediaFeatureKind::AspectRatio, MediaValue::Ratio(r)) => (env.width / env.height) >= *r,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Selector matching element proxy
// ---------------------------------------------------------------------------

pub struct SelElementProxy<'a> {
    pub dom: &'a Dom,
    pub id: NodeId,
    pub state: &'a ElementState,
    pub target_pseudo: Option<Pseudo>,
}

impl<'a> Clone for SelElementProxy<'a> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<'a> Copy for SelElementProxy<'a> {}

impl<'a> std::fmt::Debug for SelElementProxy<'a> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SelElement({})", self.id)
    }
}

impl<'a> SelElement for SelElementProxy<'a> {
    type Impl = crate::css::Selectors;

    fn opaque(&self) -> selectors::OpaqueElement {
        selectors::OpaqueElement::new(&self.id)
    }

    fn parent_element(&self) -> Option<Self> {
        self.dom
            .parent(self.id)
            .filter(|&p| self.dom.is_element(p))
            .map(|p| SelElementProxy {
                dom: self.dom,
                id: p,
                state: self.state,
                target_pseudo: None,
            })
    }

    fn parent_node_is_shadow_root(&self) -> bool {
        false
    }

    fn containing_shadow_host(&self) -> Option<Self> {
        None
    }

    fn is_pseudo_element(&self) -> bool {
        self.target_pseudo.is_some()
    }

    fn prev_sibling_element(&self) -> Option<Self> {
        let mut cur = self.dom.nodes[self.id].prev_sibling;
        while cur != crate::dom::NO_NODE {
            if self.dom.is_element(cur) {
                return Some(SelElementProxy {
                    dom: self.dom,
                    id: cur,
                    state: self.state,
                    target_pseudo: None,
                });
            }
            cur = self.dom.nodes[cur].prev_sibling;
        }
        None
    }

    fn next_sibling_element(&self) -> Option<Self> {
        let mut cur = self.dom.nodes[self.id].next_sibling;
        while cur != crate::dom::NO_NODE {
            if self.dom.is_element(cur) {
                return Some(SelElementProxy {
                    dom: self.dom,
                    id: cur,
                    state: self.state,
                    target_pseudo: None,
                });
            }
            cur = self.dom.nodes[cur].next_sibling;
        }
        None
    }

    fn first_element_child(&self) -> Option<Self> {
        self.dom
            .element_children(self.id)
            .next()
            .map(|c| SelElementProxy {
                dom: self.dom,
                id: c,
                state: self.state,
                target_pseudo: None,
            })
    }

    fn is_html_element_in_html_document(&self) -> bool {
        true
    }

    fn has_local_name(
        &self,
        local_name: &<Self::Impl as selectors::parser::SelectorImpl>::BorrowedLocalName,
    ) -> bool {
        self.dom.node(self.id).tag() == local_name
    }

    fn has_namespace(
        &self,
        _ns: &<Self::Impl as selectors::parser::SelectorImpl>::BorrowedNamespaceUrl,
    ) -> bool {
        true
    }

    fn is_same_type(&self, other: &Self) -> bool {
        self.dom.node(self.id).tag() == self.dom.node(other.id).tag()
    }

    fn attr_matches(
        &self,
        _ns: &selectors::attr::NamespaceConstraint<
            &<Self::Impl as selectors::parser::SelectorImpl>::NamespaceUrl,
        >,
        name: &<Self::Impl as selectors::parser::SelectorImpl>::LocalName,
        operation: &selectors::attr::AttrSelectorOperation<
            &<Self::Impl as selectors::parser::SelectorImpl>::AttrValue,
        >,
    ) -> bool {
        let el = match self.dom.node(self.id).element() {
            Some(e) => e,
            None => return false,
        };
        el.attrs
            .iter()
            .any(|(k, v)| k == name.as_str() && operation.eval_str(v))
    }

    fn match_non_ts_pseudo_class(
        &self,
        pc: &crate::css::PseudoClass,
        _context: &mut MatchingContext<Self::Impl>,
    ) -> bool {
        self.state.matches(pc)
    }

    fn match_pseudo_element(
        &self,
        pe: &crate::css::Pseudo,
        _context: &mut MatchingContext<Self::Impl>,
    ) -> bool {
        self.target_pseudo == Some(*pe)
    }

    fn apply_selector_flags(&self, _flags: selectors::matching::ElementSelectorFlags) {}

    fn is_link(&self) -> bool {
        self.dom.node(self.id).tag() == "a"
    }

    fn is_html_slot_element(&self) -> bool {
        false
    }

    fn has_id(
        &self,
        id: &<Self::Impl as selectors::parser::SelectorImpl>::Identifier,
        _case_sensitivity: selectors::attr::CaseSensitivity,
    ) -> bool {
        self.dom
            .node(self.id)
            .element()
            .and_then(|e| e.id())
            .map(|i| i == id.as_str())
            .unwrap_or(false)
    }

    fn has_class(
        &self,
        name: &<Self::Impl as selectors::parser::SelectorImpl>::Identifier,
        _case_sensitivity: selectors::attr::CaseSensitivity,
    ) -> bool {
        self.dom
            .node(self.id)
            .element()
            .map(|e| e.has_class(name.as_str()))
            .unwrap_or(false)
    }

    fn has_custom_state(
        &self,
        _name: &<Self::Impl as selectors::parser::SelectorImpl>::Identifier,
    ) -> bool {
        false
    }

    fn imported_part(
        &self,
        _name: &<Self::Impl as selectors::parser::SelectorImpl>::Identifier,
    ) -> Option<<Self::Impl as selectors::parser::SelectorImpl>::Identifier> {
        None
    }

    fn is_part(&self, _name: &<Self::Impl as selectors::parser::SelectorImpl>::Identifier) -> bool {
        false
    }

    fn is_empty(&self) -> bool {
        self.dom.nodes[self.id].first_child == crate::dom::NO_NODE
    }

    fn is_root(&self) -> bool {
        self.dom
            .parent(self.id)
            .map(|p| p == self.dom.document)
            .unwrap_or(false)
    }

    fn ignores_nth_child_selectors(&self) -> bool {
        false
    }

    fn add_element_unique_hashes(&self, _filter: &mut selectors::bloom::BloomFilter) -> bool {
        false
    }

    fn subtree_filter(&self) -> u64 {
        0
    }

    fn subtree_may_have_hashes(&self, _hashes: u64) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------
// Cascade
// ---------------------------------------------------------------------------

pub struct CascadeOutput {
    pub styles: HashMap<NodeId, ComputedStyle>,
    pub pseudos: HashMap<(NodeId, Pseudo), ComputedStyle>,
    pub root_font_size: f32,
}

pub struct CascadeInput<'a> {
    pub dom: &'a Dom,
    pub candidates: &'a [MatchCandidate],
    pub states: &'a HashMap<NodeId, ElementState>,
    pub viewport_w: f32,
    pub viewport_h: f32,
    pub dark: bool,
    pub reduced_motion: bool,
}

pub fn compute_styles(input: &CascadeInput) -> CascadeOutput {
    let styles = &mut HashMap::new();
    let pseudos = &mut HashMap::new();
    let mut root_font_size = 16.0;
    let media_env = MediaEnv {
        width: input.viewport_w,
        height: input.viewport_h,
        dark: input.dark,
        reduced_motion: input.reduced_motion,
    };
    let root_element = input
        .dom
        .element_children(input.dom.document)
        .next()
        .unwrap_or(input.dom.document);
    let base = ComputedStyle::default_for_root();
    cascade_element(
        input,
        &media_env,
        root_element,
        &base,
        styles,
        pseudos,
        &mut root_font_size,
    );
    CascadeOutput {
        styles: std::mem::take(styles),
        pseudos: std::mem::take(pseudos),
        root_font_size,
    }
}

impl ComputedStyle {
    pub fn default_for_root() -> Self {
        let mut s = ComputedStyle::default();
        s.display = Display::Block;
        s
    }
}

struct MatchedDecl<'a> {
    origin: Origin,
    specificity: u32,
    decl: &'a crate::css::Declaration,
}

/// SelectorVisitor that detects pseudo-element components.
struct PseudoDetector {
    found: bool,
}

impl selectors::visitor::SelectorVisitor for PseudoDetector {
    type Impl = crate::css::Selectors;

    fn visit_simple_selector(&mut self, c: &selectors::parser::Component<Self::Impl>) -> bool {
        if matches!(c, selectors::parser::Component::PseudoElement(_)) {
            self.found = true;
            return false;
        }
        true
    }
}

fn selector_has_pseudo(selector: &selectors::parser::Selector<crate::css::Selectors>) -> bool {
    let mut d = PseudoDetector { found: false };
    selector.visit(&mut d);
    d.found
}

fn match_declarations<'a>(
    input: &CascadeInput<'a>,
    node: NodeId,
    state: &ElementState,
    target_pseudo: Option<Pseudo>,
    candidates: &'a [MatchCandidate],
) -> Vec<MatchedDecl<'a>> {
    let proxy = SelElementProxy {
        dom: input.dom,
        id: node,
        state,
        target_pseudo,
    };
    let mut caches = SelectorCaches::default();
    let mut out = Vec::new();
    for c in candidates {
        // Match each selector with the mode it requires: pseudo-element
        // selectors need ForStatelessPseudoElement, plain ones Normal.
        for (si, selector) in c.selectors.slice().iter().enumerate() {
            let has_pseudo = selector_has_pseudo(selector);
            if has_pseudo != target_pseudo.is_some() {
                continue;
            }
            let mut ctx = MatchingContext::new(
                if has_pseudo {
                    MatchingMode::ForStatelessPseudoElement
                } else {
                    MatchingMode::Normal
                },
                None,
                &mut caches,
                selectors::context::QuirksMode::NoQuirks,
                NeedsSelectorFlags::No,
                MatchingForInvalidation::No,
            );
            if selectors::matching::matches_selector(selector, 0, None, proxy, &mut ctx) {
                let spec = c.specificities.get(si).copied().unwrap_or(0);
                for d in &c.decls {
                    out.push(MatchedDecl {
                        origin: c.origin,
                        specificity: spec,
                        decl: d,
                    });
                }
            }
        }
    }
    out
}

/// Sort per css-cascade-4 (ascending): UA normal < embedder normal < author
/// normal < author important < embedder important < UA important.
/// Animations/transitions are layered separately by the engine.
fn cascade_sort_key<'a>(m: &MatchedDecl<'a>) -> (u8, u32, u32) {
    let rank = match (m.origin, m.decl.important) {
        (Origin::UserAgent, false) => 0,
        (Origin::Embedder, false) => 1,
        (Origin::Author, false) => 2,
        (Origin::Author, true) => 3,
        (Origin::Embedder, true) => 4,
        (Origin::UserAgent, true) => 5,
    };
    (rank, m.specificity, m.decl.order)
}

fn cascade_element(
    input: &CascadeInput,
    media_env: &MediaEnv,
    node: NodeId,
    parent_style: &ComputedStyle,
    styles: &mut HashMap<NodeId, ComputedStyle>,
    pseudos: &mut HashMap<(NodeId, Pseudo), ComputedStyle>,
    root_font_size: &mut f32,
) {
    let _ = media_env;
    let state = input.states.get(&node).copied().unwrap_or_default();
    let style = &mut ComputedStyle::child_from_parent(parent_style);

    let candidates = &input.candidates;
    let mut matched = match_declarations(input, node, &state, None, candidates);
    matched.sort_by_key(cascade_sort_key);

    // Custom properties first (substitution for the rest of this element).
    for m in &matched {
        if let PropertyId::Custom(name) = &m.decl.prop {
            if let Some(v) =
                substitute_vars(&m.decl.raw, &|n| style.custom_properties.get(n).cloned())
            {
                style.custom_properties.insert(name.clone(), v);
            }
        }
    }

    // Two-pass: font-size first (em in other decls resolves against own size).
    for m in &matched {
        if m.decl.prop == PropertyId::FontSize {
            apply_declaration(input, style, m.decl, *root_font_size);
        }
    }
    for m in &matched {
        if m.decl.prop != PropertyId::FontSize {
            apply_declaration(input, style, m.decl, *root_font_size);
        }
    }

    if node
        == input
            .dom
            .element_children(input.dom.document)
            .next()
            .unwrap_or(usize::MAX)
    {
        *root_font_size = style.font_size;
    }

    // Pseudo-element styles.
    for pe in [Pseudo::Before, Pseudo::After, Pseudo::Placeholder] {
        let mut pmatched = match_declarations(input, node, &state, Some(pe), candidates);
        if pmatched.is_empty() {
            continue;
        }
        pmatched.sort_by_key(cascade_sort_key);
        let pstyle = &mut style.clone();
        for m in &pmatched {
            if m.decl.prop == PropertyId::FontSize {
                apply_declaration(input, pstyle, m.decl, *root_font_size);
            }
        }
        for m in &pmatched {
            if m.decl.prop != PropertyId::FontSize {
                apply_declaration(input, pstyle, m.decl, *root_font_size);
            }
        }
        pseudos.insert((node, pe), pstyle.clone());
    }

    styles.insert(node, style.clone());

    for child in input.dom.element_children(node).collect::<Vec<_>>() {
        cascade_element(
            input,
            media_env,
            child,
            style,
            styles,
            pseudos,
            root_font_size,
        );
    }
}

fn apply_declaration(
    input: &CascadeInput,
    style: &mut ComputedStyle,
    d: &crate::css::Declaration,
    root_font_size: f32,
) {
    let env = ValueEnv {
        font_size: style.font_size,
        root_font_size,
        viewport_w: input.viewport_w,
        viewport_h: input.viewport_h,
        current_color: Some(style.color),
    };
    let resolved = match substitute_vars(&d.raw, &|n| style.custom_properties.get(n).cloned()) {
        Some(r) => r,
        None => return, // invalid at computed-value time: declaration dropped
    };
    let parsed = match parse_declaration(&d.prop, &resolved, &env) {
        Some(p) => p,
        None => return,
    };
    apply_parsed(style, &d.prop, parsed);
}

fn apply_parsed(style: &mut ComputedStyle, prop: &PropertyId, pv: ParsedValue) {
    use crate::decl::ParsedValue as PV;

    // CSS-wide keywords.
    if let PV::Keyword(kw) = &pv {
        match kw.as_str() {
            "inherit" => return, // parent values are already the base
            "initial" | "unset" | "revert" => {
                if ComputedStyle::is_inherited_prop(prop) {
                    return;
                }
                match prop {
                    PropertyId::Opacity => style.opacity = 1.0,
                    PropertyId::Transform => {
                        style.transform = crate::values::TransformList::default()
                    }
                    PropertyId::BoxShadow => style.shadows = Vec::new(),
                    PropertyId::BackgroundColor | PropertyId::Background => {
                        style.background = Vec::new();
                    }
                    PropertyId::Display => style.display = Display::Inline,
                    PropertyId::Margin => style.margin = [Length::Px(0.0); 4],
                    PropertyId::Padding => style.padding = [LenPct::Px(0.0); 4],
                    PropertyId::BorderRadius => style.radius = [LenPct::Px(0.0); 4],
                    PropertyId::Filter => style.filters = Vec::new(),
                    PropertyId::BackdropFilter => style.backdrop_filters = Vec::new(),
                    PropertyId::ClipPath => style.clip_path = None,
                    _ => {}
                }
                return;
            }
            _ => {}
        }
    }

    match (prop.clone(), pv) {
        (PropertyId::Display, PV::Keyword(k)) => style.display = parse_display(&k),
        (PropertyId::Position, PV::Keyword(k)) => style.position = parse_position(&k),
        (PropertyId::ZIndex, PV::ZIndex(v)) => style.z_index = v,
        (PropertyId::Top, PV::Length(v)) => style.inset[0] = v,
        (PropertyId::Right, PV::Length(v)) => style.inset[1] = v,
        (PropertyId::Bottom, PV::Length(v)) => style.inset[2] = v,
        (PropertyId::Left, PV::Length(v)) => style.inset[3] = v,
        (PropertyId::Inset, PV::Sides(v)) => style.inset = v,
        (PropertyId::Width, PV::Length(v)) => style.width = v,
        (PropertyId::Width, PV::AutoKw) => style.width = Length::Auto,
        (PropertyId::Height, PV::Length(v)) => style.height = v,
        (PropertyId::Height, PV::AutoKw) => style.height = Length::Auto,
        (PropertyId::MinWidth, PV::Length(v)) => style.min_width = v,
        (PropertyId::MinHeight, PV::Length(v)) => style.min_height = v,
        (PropertyId::MaxWidth, PV::Length(v)) => style.max_width = v,
        (PropertyId::MaxHeight, PV::Length(v)) => style.max_height = v,
        (PropertyId::MinWidth, PV::AutoKw) => style.min_width = Length::Auto,
        (PropertyId::MinHeight, PV::AutoKw) => style.min_height = Length::Auto,
        (PropertyId::MaxWidth, PV::AutoKw) | (PropertyId::MaxWidth, PV::NoneKw) => {
            style.max_width = Length::Auto
        }
        (PropertyId::MaxHeight, PV::AutoKw) | (PropertyId::MaxHeight, PV::NoneKw) => {
            style.max_height = Length::Auto
        }
        (PropertyId::AspectRatio, PV::AspectRatio(v)) => style.aspect_ratio = Some(v),
        (PropertyId::Margin, PV::Sides(v)) => style.margin = v,
        (PropertyId::MarginTop, PV::Length(v)) => style.margin[0] = v,
        (PropertyId::MarginRight, PV::Length(v)) => style.margin[1] = v,
        (PropertyId::MarginBottom, PV::Length(v)) => style.margin[2] = v,
        (PropertyId::MarginLeft, PV::Length(v)) => style.margin[3] = v,
        (PropertyId::MarginTop, PV::AutoKw) => style.margin[0] = Length::Auto,
        (PropertyId::MarginRight, PV::AutoKw) => style.margin[1] = Length::Auto,
        (PropertyId::MarginBottom, PV::AutoKw) => style.margin[2] = Length::Auto,
        (PropertyId::MarginLeft, PV::AutoKw) => style.margin[3] = Length::Auto,
        (PropertyId::Padding, PV::Sides(v)) => {
            style.padding = [
                to_lenpct(v[0]),
                to_lenpct(v[1]),
                to_lenpct(v[2]),
                to_lenpct(v[3]),
            ];
        }
        (PropertyId::PaddingTop, PV::Length(v)) => style.padding[0] = to_lenpct(v),
        (PropertyId::PaddingRight, PV::Length(v)) => style.padding[1] = to_lenpct(v),
        (PropertyId::PaddingBottom, PV::Length(v)) => style.padding[2] = to_lenpct(v),
        (PropertyId::PaddingLeft, PV::Length(v)) => style.padding[3] = to_lenpct(v),
        (PropertyId::Gap, PV::Sides(v)) => {
            style.row_gap = v[0];
            style.column_gap = v[1];
        }
        (PropertyId::RowGap, PV::Length(v)) => style.row_gap = v,
        (PropertyId::ColumnGap, PV::Length(v)) => style.column_gap = v,
        (PropertyId::BorderRadius, PV::RadiusSides(v)) => style.radius = v,
        (PropertyId::BackgroundColor, PV::Color(c)) => {
            if let Some(top) = style.background.last_mut() {
                top.color = Some(c);
            } else {
                style.background.push(BackgroundLayer {
                    color: Some(c),
                    image: None,
                });
            }
        }
        (PropertyId::BackgroundImage, PV::BgLayers(layers)) => {
            style.background = layers;
        }
        (PropertyId::Background, PV::BgLayers(layers)) => {
            style.background = layers;
        }
        (PropertyId::Background, PV::Color(c)) => {
            style.background = vec![BackgroundLayer {
                color: Some(c),
                image: None,
            }];
        }
        (PropertyId::Background, PV::Keyword(k)) if k == "none" => {
            style.background = Vec::new();
        }
        (PropertyId::BoxShadow, PV::Shadows(v)) => style.shadows = v,
        (PropertyId::TextShadow, PV::Shadows(v)) => style.text_shadows = v,
        (PropertyId::Opacity, PV::Num(v)) => style.opacity = v.clamp(0.0, 1.0),
        (PropertyId::Overflow, PV::Keyword(k)) => {
            let o = parse_overflow(&k);
            style.overflow_x = o;
            style.overflow_y = o;
        }
        (PropertyId::OverflowX, PV::Keyword(k)) => style.overflow_x = parse_overflow(&k),
        (PropertyId::OverflowY, PV::Keyword(k)) => style.overflow_y = parse_overflow(&k),
        (
            PropertyId::Transform | PropertyId::Translate | PropertyId::Rotate | PropertyId::Scale,
            PV::Transform(t),
        ) => {
            style.transform = t;
        }
        (PropertyId::TransformOrigin, PV::Keyword(k)) => {
            style.transform_origin = parse_transform_origin(&k);
        }
        (PropertyId::Filter, PV::Filters(f)) => style.filters = f,
        (PropertyId::BackdropFilter, PV::Filters(f)) => style.backdrop_filters = f,
        (PropertyId::ClipPath, PV::ClipPath(c)) => style.clip_path = Some(c),
        (PropertyId::Color, PV::Color(c)) => style.color = c,
        (PropertyId::FontFamily, PV::Fonts(f)) => style.font_family = f,
        (PropertyId::FontSize, PV::Length(v)) => {
            style.font_size = match v {
                Length::Px(px) => px.max(1.0),
                Length::Pct(p) => style.font_size * p,
                Length::Auto => style.font_size,
            };
        }
        (PropertyId::FontSize, PV::LenPct(v)) => {
            style.font_size = v.resolve(style.font_size).max(1.0)
        }
        (PropertyId::FontWeight, PV::Num(v)) => style.font_weight = v,
        (PropertyId::FontStyle, PV::Keyword(k)) => {
            style.font_style_italic = k.contains("italic") || k.contains("oblique")
        }
        (PropertyId::FontVariantNumeric, PV::Keyword(k)) => {
            style.tabular_nums = k.contains("tabular-nums")
        }
        (PropertyId::FontFeatureSettings, PV::Keyword(k)) => {
            style.font_features = k
                .split(',')
                .map(|s| s.trim().trim_matches('"').to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
        (PropertyId::LineHeight, PV::LineHeight(v)) => style.line_height = v,
        (PropertyId::LetterSpacing, PV::Num(v)) => style.letter_spacing = v,
        (PropertyId::WordSpacing, PV::Num(v)) => style.word_spacing = v,
        (PropertyId::TextAlign, PV::Keyword(k)) => {
            style.text_align = match &*k {
                "left" => TextAlign::Left,
                "center" => TextAlign::Center,
                "right" => TextAlign::Right,
                "justify" => TextAlign::Justify,
                _ => TextAlign::Start,
            };
        }
        (PropertyId::TextTransform, PV::Keyword(k)) => {
            style.text_transform = match &*k {
                "uppercase" => TextTransform::Uppercase,
                "lowercase" => TextTransform::Lowercase,
                "capitalize" => TextTransform::Capitalize,
                _ => TextTransform::None,
            };
        }
        (PropertyId::WhiteSpace, PV::Keyword(k)) => {
            style.white_space = match &*k {
                "nowrap" => WhiteSpace::Nowrap,
                "pre" => WhiteSpace::Pre,
                "pre-wrap" => WhiteSpace::PreWrap,
                "pre-line" => WhiteSpace::PreLine,
                _ => WhiteSpace::Normal,
            };
        }
        (PropertyId::OverflowWrap, PV::Keyword(k)) => {
            style.overflow_wrap_break = k == "break-word" || k == "anywhere"
        }
        (PropertyId::WordBreak, PV::Keyword(k)) => {
            style.overflow_wrap_break = k == "break-all" || k == "break-word"
        }
        (PropertyId::TextOverflow, PV::Keyword(k)) => {
            style.text_overflow_ellipsis = k == "ellipsis"
        }
        (PropertyId::LineClamp, PV::Order(v)) | (PropertyId::WebkitLineClamp, PV::Order(v)) => {
            style.line_clamp = v.max(0) as u32
        }
        (PropertyId::TextDecoration, PV::Keyword(k)) => {
            if k.contains("underline") {
                style.underline = true;
            } else if k == "none" {
                style.underline = false;
            }
        }
        (PropertyId::TextDecorationLine, PV::Keyword(k)) => {
            style.underline = k.contains("underline");
        }
        (PropertyId::TextDecorationColor, PV::Color(c)) => style.underline_color = c,
        (PropertyId::FlexDirection, PV::Keyword(k)) => {
            style.flex_direction = match &*k {
                "row-reverse" => FlexDirection::RowReverse,
                "column" => FlexDirection::Column,
                "column-reverse" => FlexDirection::ColumnReverse,
                _ => FlexDirection::Row,
            };
        }
        (PropertyId::FlexWrap, PV::Keyword(k)) => {
            style.flex_wrap = match &*k {
                "wrap" => FlexWrap::Wrap,
                "wrap-reverse" => FlexWrap::WrapReverse,
                _ => FlexWrap::NoWrap,
            };
        }
        (PropertyId::FlexFlow, PV::Keyword(_)) => {}
        (PropertyId::Flex, PV::Flex(g, s, b)) => {
            style.flex_grow = g;
            style.flex_shrink = s;
            style.flex_basis = b;
        }
        (PropertyId::FlexGrow, PV::Num(v)) => style.flex_grow = v,
        (PropertyId::FlexShrink, PV::Num(v)) => style.flex_shrink = v,
        (PropertyId::FlexBasis, PV::Length(v)) => style.flex_basis = v,
        (PropertyId::FlexBasis, PV::AutoKw) => style.flex_basis = Length::Auto,
        (PropertyId::JustifyContent, PV::Keyword(k)) => {
            style.justify_content = parse_align(&k);
        }
        (PropertyId::AlignItems, PV::Keyword(k)) => style.align_items = parse_align(&k),
        (PropertyId::AlignSelf, PV::Keyword(k)) => {
            if k == "auto" {
                style.align_self = None;
            } else {
                style.align_self = Some(parse_align(&k));
            }
        }
        (PropertyId::AlignContent, PV::Keyword(k)) => style.align_content = parse_align(&k),
        (PropertyId::Order, PV::Order(v)) => style.order = v,
        (PropertyId::GridTemplateColumns, PV::GridTemplate(t)) => {
            style.grid_template_columns = Some(t)
        }
        (PropertyId::GridTemplateRows, PV::GridTemplate(t)) => style.grid_template_rows = Some(t),
        (PropertyId::GridAutoFlow, PV::Keyword(k)) => {
            style.grid_auto_flow_row = !k.contains("column")
        }
        (PropertyId::GridColumn, PV::GridLine(l)) => style.grid_col = l,
        (PropertyId::GridRow, PV::GridLine(l)) => style.grid_row = l,
        (PropertyId::ObjectFit, PV::Keyword(k)) => {
            style.object_fit = match &*k {
                "contain" => ObjectFit::Contain,
                "cover" => ObjectFit::Cover,
                "none" => ObjectFit::None,
                "scale-down" => ObjectFit::ScaleDown,
                _ => ObjectFit::Fill,
            };
        }
        (PropertyId::Visibility, PV::Keyword(k)) => {
            style.visibility_hidden = k == "hidden" || k == "collapse"
        }
        (PropertyId::PointerEvents, PV::Keyword(k)) => style.pointer_events_none = k == "none",
        (PropertyId::UserSelect, PV::Keyword(_)) => {}
        (PropertyId::Cursor, PV::Keyword(k)) => {
            style.cursor = match &*k {
                "pointer" => Cursor::Pointer,
                "text" => Cursor::Text,
                "grab" => Cursor::Grab,
                "grabbing" => Cursor::Grabbing,
                "not-allowed" => Cursor::NotAllowed,
                "none" => Cursor::None,
                _ => Cursor::Default,
            };
        }
        (PropertyId::AccentColor, PV::Color(c)) => style.accent_color = Some(c),
        (PropertyId::Content, PV::Content(s)) => style.content = Some(s.to_string()),
        (PropertyId::Content, PV::NoneKw) => style.content = None,
        (PropertyId::Transition, PV::Transition(specs)) => {
            style.transition = build_transition(&specs);
        }
        (PropertyId::TransitionProperty, PV::Transition(specs)) => {
            style.transition.props = specs.iter().map(|s| s.property.clone()).collect();
        }
        (PropertyId::Animation, PV::Animations(specs)) => {
            style.animations = specs;
        }
        (PropertyId::AnimationName, PV::Animations(specs)) => {
            style.animations = specs;
        }
        (PropertyId::BoxSizing, PV::Keyword(k)) => {
            style.box_sizing_border = k == "border-box";
        }
        (PropertyId::Appearance, PV::Keyword(k)) => {
            style.appearance_none = k == "none";
        }
        (PropertyId::Font, PV::Keyword(_)) => {}
        _ => {}
    }
}

fn to_lenpct(v: Length) -> LenPct {
    match v {
        Length::Px(p) => LenPct::Px(p),
        Length::Pct(p) => LenPct::Pct(p),
        Length::Auto => LenPct::Px(0.0),
    }
}

fn parse_display(k: &str) -> Display {
    match k {
        "block" => Display::Block,
        "inline" => Display::Inline,
        "inline-block" => Display::InlineBlock,
        "flex" => Display::Flex,
        "inline-flex" => Display::InlineFlex,
        "grid" => Display::Grid,
        "inline-grid" => Display::InlineGrid,
        "none" => Display::None,
        "contents" => Display::Contents,
        _ => Display::Inline,
    }
}

fn parse_position(k: &str) -> Position {
    match k {
        "relative" => Position::Relative,
        "absolute" => Position::Absolute,
        "fixed" => Position::Fixed,
        "sticky" => Position::Sticky,
        _ => Position::Static,
    }
}

fn parse_overflow(k: &str) -> Overflow {
    match k {
        "hidden" => Overflow::Hidden,
        "scroll" => Overflow::Scroll,
        "auto" => Overflow::Auto,
        _ => Overflow::Visible,
    }
}

fn parse_align(k: &str) -> AlignKeyword {
    match k {
        "flex-start" | "start" | "left" | "top" => AlignKeyword::Start,
        "flex-end" | "end" | "right" | "bottom" => AlignKeyword::End,
        "center" => AlignKeyword::Center,
        "stretch" => AlignKeyword::Stretch,
        "baseline" => AlignKeyword::Baseline,
        "space-between" => AlignKeyword::SpaceBetween,
        "space-around" => AlignKeyword::SpaceAround,
        "space-evenly" => AlignKeyword::SpaceEvenly,
        _ => AlignKeyword::Start,
    }
}

fn parse_transform_origin(k: &str) -> [LenPct; 2] {
    let parts: Vec<&str> = k.split_ascii_whitespace().collect();
    let parse = |s: &str| -> LenPct {
        match s {
            "top" | "left" => LenPct::Pct(0.0),
            "bottom" | "right" => LenPct::Pct(1.0),
            "center" => LenPct::Pct(0.5),
            other => crate::decl::parse_lenpct_str(other, &ValueEnv::default())
                .unwrap_or(LenPct::Pct(0.5)),
        }
    };
    match parts.len() {
        0 => [LenPct::Pct(0.5), LenPct::Pct(0.5)],
        1 => {
            let v = parse(parts[0]);
            // single keyword applies to x; y=50%
            [v, LenPct::Pct(0.5)]
        }
        _ => [parse(parts[0]), parse(parts[1])],
    }
}

fn build_transition(specs: &[crate::decl::TransitionSpec]) -> TransitionCascade {
    let mut t = TransitionCascade::default();
    for s in specs {
        t.props.push(s.property.clone());
        t.durations.push(s.duration);
        t.easings.push(s.easing.clone());
        t.delays.push(s.delay);
    }
    t
}
