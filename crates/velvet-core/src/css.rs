//! CSS parsing: stylesheet structure, selectors (via the `selectors` crate —
//! Servo's production selector engine, so parsing/matching/specificity are
//! spec-accurate), @media, @keyframes, @font-face, @supports, nesting (`&`).

use crate::values::{Easing, Length};
use cssparser::{Parser, ParserState, ToCss};
use selectors::parser::{
    NonTSPseudoClass, ParseRelative, Parser as SelectorParser, PseudoElement, Selector,
    SelectorImpl, SelectorList, SelectorParseErrorKind,
};
use std::cell::Cell;
use std::fmt;

// ---------------------------------------------------------------------------
// Selector implementation types
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Atom(pub String);

impl Atom {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'a> From<&'a str> for Atom {
    fn from(s: &'a str) -> Self {
        Atom(s.to_lowercase())
    }
}

impl Default for Atom {
    fn default() -> Self {
        Atom(String::new())
    }
}

impl AsRef<str> for Atom {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::borrow::Borrow<str> for Atom {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl ToCss for Atom {
    fn to_css<W>(&self, dest: &mut W) -> fmt::Result
    where
        W: fmt::Write,
    {
        cssparser::serialize_identifier(&self.0, dest)
    }
}

impl precomputed_hash::PrecomputedHash for Atom {
    fn precomputed_hash(&self) -> u32 {
        let mut h: u32 = 0x811c9dc5;
        for b in self.0.as_bytes() {
            h ^= *b as u32;
            h = h.wrapping_mul(0x01000193);
        }
        h
    }
}

/// Non tree-structural pseudo-classes (user-action + control state).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PseudoClass {
    Hover,
    Active,
    Focus,
    FocusVisible,
    FocusWithin,
    Checked,
    Disabled,
    Enabled,
    ReadOnly,
    PlaceholderShown,
}

impl NonTSPseudoClass for PseudoClass {
    fn is_active_or_hover(&self) -> bool {
        matches!(self, PseudoClass::Hover | PseudoClass::Active)
    }

    fn is_user_action_state(&self) -> bool {
        matches!(
            self,
            PseudoClass::Hover
                | PseudoClass::Active
                | PseudoClass::Focus
                | PseudoClass::FocusVisible
                | PseudoClass::FocusWithin
        )
    }
}

impl ToCss for PseudoClass {
    fn to_css<W>(&self, dest: &mut W) -> fmt::Result
    where
        W: fmt::Write,
    {
        dest.write_str(match self {
            PseudoClass::Hover => ":hover",
            PseudoClass::Active => ":active",
            PseudoClass::Focus => ":focus",
            PseudoClass::FocusVisible => ":focus-visible",
            PseudoClass::FocusWithin => ":focus-within",
            PseudoClass::Checked => ":checked",
            PseudoClass::Disabled => ":disabled",
            PseudoClass::Enabled => ":enabled",
            PseudoClass::ReadOnly => ":read-only",
            PseudoClass::PlaceholderShown => ":placeholder-shown",
        })
    }
}

/// Pseudo-elements we support.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Pseudo {
    Before,
    After,
    Placeholder,
}

impl PseudoElement for Pseudo {
    fn accepts_state_pseudo_classes(&self) -> bool {
        false
    }
}

impl ToCss for Pseudo {
    fn to_css<W>(&self, dest: &mut W) -> fmt::Result
    where
        W: fmt::Write,
    {
        dest.write_str(match self {
            Pseudo::Before => "::before",
            Pseudo::After => "::after",
            Pseudo::Placeholder => "::placeholder",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Selectors;

impl SelectorImpl for Selectors {
    type ExtraMatchingData<'a> = ();
    type AttrValue = Atom;
    type Identifier = Atom;
    type LocalName = Atom;
    type NamespaceUrl = Atom;
    type NamespacePrefix = Atom;
    type BorrowedLocalName = str;
    type BorrowedNamespaceUrl = str;
    type NonTSPseudoClass = PseudoClass;
    type PseudoElement = Pseudo;
}

fn unsupported_pseudo() -> cssparser::ParseError<SelectorParseErrorKind> {
    cssparser::ParseError::custom(SelectorParseErrorKind::UnsupportedPseudoClassOrElement)
}

/// The `selectors`-crate Parser: which pseudo-classes/elements we accept.
#[derive(Debug, Default)]
pub struct SelectorParserImpl;

impl<'i> SelectorParser<'i> for SelectorParserImpl {
    type Impl = Selectors;
    type Error = SelectorParseErrorKind;

    fn parse_non_ts_pseudo_class(
        &self,
        name: &str,
    ) -> Result<PseudoClass, cssparser::ParseError<SelectorParseErrorKind>> {
        match name.to_ascii_lowercase().as_str() {
            "hover" => Ok(PseudoClass::Hover),
            "active" => Ok(PseudoClass::Active),
            "focus" => Ok(PseudoClass::Focus),
            "focus-visible" => Ok(PseudoClass::FocusVisible),
            "focus-within" => Ok(PseudoClass::FocusWithin),
            "checked" => Ok(PseudoClass::Checked),
            "disabled" => Ok(PseudoClass::Disabled),
            "enabled" => Ok(PseudoClass::Enabled),
            "read-only" => Ok(PseudoClass::ReadOnly),
            "placeholder-shown" => Ok(PseudoClass::PlaceholderShown),
            _ => Err(unsupported_pseudo()),
        }
    }

    fn parse_pseudo_element(
        &self,
        name: &str,
    ) -> Result<Pseudo, cssparser::ParseError<SelectorParseErrorKind>> {
        match name.to_ascii_lowercase().as_str() {
            "before" => Ok(Pseudo::Before),
            "after" => Ok(Pseudo::After),
            "placeholder" => Ok(Pseudo::Placeholder),
            _ => Err(unsupported_pseudo()),
        }
    }

    fn parse_parent_selector(&self) -> bool {
        true // CSS nesting (`&`)
    }

    fn parse_nth_child_of(&self) -> bool {
        true // :nth-child(An+B of S)
    }
}

pub type ParsedSelector = Selector<Selectors>;

pub fn parse_selector_list(text: &str) -> Option<SelectorList<Selectors>> {
    let mut parser = Parser::new(text);
    SelectorList::parse(&SelectorParserImpl, &mut parser, ParseRelative::No).ok()
}

// ---------------------------------------------------------------------------
// Stylesheet structure
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Declaration {
    pub prop: PropertyId,
    /// Raw token text of the value (var() substitution happens at compute time).
    pub raw: Box<str>,
    pub important: bool,
    /// Source order within the whole stylesheet set (cascade tie-breaker).
    pub order: u32,
}

#[derive(Debug, Clone)]
pub struct StyleRule {
    pub selectors: SelectorList<Selectors>,
    /// Specificity per selector index (SelectorList::slice() order).
    pub specificities: Vec<u32>,
    pub decls: Vec<Declaration>,
    /// Rules nested inside this one (CSS nesting, already resolved with `&`).
    pub nested: Vec<Rule>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaFeatureKind {
    Width,
    Height,
    Orientation,
    ColorScheme,
    ReducedMotion,
    AspectRatio,
    Resolution,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MediaValue {
    Length(Length),
    Keyword(String),
    Ratio(f32),
    /// Resolution in dppx (CSS px per device px).
    Resolution(f32),
}

#[derive(Debug, Clone, PartialEq)]
pub enum MediaConstraint {
    Min(MediaValue),
    Max(MediaValue),
    Exact(MediaValue),
    Between(MediaValue, MediaValue),
}

/// One feature test inside a media query; a query is an AND over these.
#[derive(Debug, Clone)]
pub struct MediaFeature {
    pub kind: MediaFeatureKind,
    pub constraint: Option<MediaConstraint>,
}

#[derive(Debug, Clone)]
pub struct MediaQuery {
    /// `not` negates the whole (AND-combined) feature list.
    pub negated: bool,
    pub features: Vec<MediaFeature>,
}

#[derive(Debug, Clone)]
pub struct MediaRule {
    pub queries: Vec<MediaQuery>, // OR of queries
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone)]
pub struct Keyframe {
    pub offset: f32,
    pub easing: Option<Easing>,
    pub decls: Vec<Declaration>,
}

#[derive(Debug, Clone)]
pub struct KeyframesRule {
    pub name: String,
    pub frames: Vec<Keyframe>,
}

#[derive(Debug, Clone)]
pub struct FontFace {
    pub family: String,
    pub src: String,
    pub weight: Option<f32>,
    pub style: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Rule {
    Style(StyleRule),
    Media(MediaRule),
    Keyframes(KeyframesRule),
    FontFace(FontFace),
    /// `@import url(...)`: resolved synchronously by the engine via the
    /// embedder asset loader.
    Import(String),
    /// `@layer name? { ... }` — layered rules cascade below unlayered author
    /// rules; `path` identifies the (possibly nested) layer name.
    Layer {
        path: Vec<String>,
        rules: Vec<Rule>,
    },
    /// `@layer a, b;` declaration only: registers layer order.
    LayerDecl(Vec<String>),
    /// Parsed and evaluated-true (we support what we parse; used by @supports).
    Group(Vec<Rule>),
}

#[derive(Debug, Clone, Default)]
pub struct Stylesheet {
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Origin {
    /// Engine built-in sheet.
    UserAgent = 0,
    /// Embedder theme layer.
    Embedder = 1,
    /// Page/document styles.
    Author = 2,
}

// ---------------------------------------------------------------------------
// Property ids
// ---------------------------------------------------------------------------

macro_rules! props {
    ($( $variant:ident => $name:literal ),* $(,)?) => {
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum PropertyId { $( $variant, )* Custom(String) }

        impl PropertyId {
            pub fn from_name(name: &str) -> Option<PropertyId> {
                match name {
                    $( $name => Some(PropertyId::$variant), )*
                    _ => None,
                }
            }
            pub fn name(&self) -> &str {
                match self {
                    $( PropertyId::$variant => $name, )*
                    PropertyId::Custom(c) => c,
                }
            }
        }
    };
}

props! {
    Display => "display", Position => "position", ZIndex => "z-index",
    Top => "top", Right => "right", Bottom => "bottom", Left => "left", Inset => "inset",
    Width => "width", Height => "height", MinWidth => "min-width", MinHeight => "min-height",
    MaxWidth => "max-width", MaxHeight => "max-height", AspectRatio => "aspect-ratio",
    Margin => "margin", MarginTop => "margin-top", MarginRight => "margin-right",
    MarginBottom => "margin-bottom", MarginLeft => "margin-left",
    Padding => "padding", PaddingTop => "padding-top", PaddingRight => "padding-right",
    PaddingBottom => "padding-bottom", PaddingLeft => "padding-left",
    Gap => "gap", RowGap => "row-gap", ColumnGap => "column-gap",
    FlexDirection => "flex-direction", FlexWrap => "flex-wrap", FlexFlow => "flex-flow",
    Flex => "flex", FlexGrow => "flex-grow", FlexShrink => "flex-shrink", FlexBasis => "flex-basis",
    JustifyContent => "justify-content", AlignItems => "align-items", AlignSelf => "align-self",
    AlignContent => "align-content", Order => "order",
    GridTemplateColumns => "grid-template-columns", GridTemplateRows => "grid-template-rows",
    GridAutoColumns => "grid-auto-columns", GridAutoRows => "grid-auto-rows",
    GridAutoFlow => "grid-auto-flow", GridColumn => "grid-column", GridRow => "grid-row",
    GridArea => "grid-area",
    BoxSizing => "box-sizing", Background => "background", BackgroundColor => "background-color",
    BackgroundImage => "background-image", BackgroundSize => "background-size",
    BackgroundPosition => "background-position", BackgroundRepeat => "background-repeat",
    Border => "border", BorderWidth => "border-width", BorderStyle => "border-style",
    BorderColor => "border-color",
    BorderTop => "border-top", BorderRight => "border-right", BorderBottom => "border-bottom",
    BorderLeft => "border-left",
    BorderRadius => "border-radius",
    Outline => "outline", OutlineColor => "outline-color", OutlineWidth => "outline-width",
    OutlineStyle => "outline-style", OutlineOffset => "outline-offset",
    BoxShadow => "box-shadow", Opacity => "opacity",
    Overflow => "overflow", OverflowX => "overflow-x", OverflowY => "overflow-y",
    ObjectFit => "object-fit", ObjectPosition => "object-position",
    Visibility => "visibility", PointerEvents => "pointer-events", UserSelect => "user-select",
    Cursor => "cursor", AccentColor => "accent-color", CaretColor => "caret-color",
    Transform => "transform", Translate => "translate", Rotate => "rotate", Scale => "scale",
    TransformOrigin => "transform-origin", Perspective => "perspective",
    BackfaceVisibility => "backface-visibility",
    Filter => "filter", BackdropFilter => "backdrop-filter",
    ClipPath => "clip-path", MixBlendMode => "mix-blend-mode",
    WillChange => "will-change", Isolation => "isolation",
    Color => "color", Font => "font", FontFamily => "font-family", FontSize => "font-size",
    FontWeight => "font-weight", FontStyle => "font-style", FontStretch => "font-stretch",
    FontFeatureSettings => "font-feature-settings", FontVariantNumeric => "font-variant-numeric",
    LineHeight => "line-height", LetterSpacing => "letter-spacing", WordSpacing => "word-spacing",
    TextAlign => "text-align", TextTransform => "text-transform",
    TextDecoration => "text-decoration", TextDecorationLine => "text-decoration-line",
    TextDecorationColor => "text-decoration-color", TextDecorationStyle => "text-decoration-style",
    TextDecorationThickness => "text-decoration-thickness", TextDecorationSkipInk => "text-decoration-skip-ink",
    TextShadow => "text-shadow", TextOverflow => "text-overflow",
    WhiteSpace => "white-space", OverflowWrap => "overflow-wrap", WordBreak => "word-break",
    LineClamp => "line-clamp", WebkitLineClamp => "-webkit-line-clamp",
    Direction => "direction", VerticalAlign => "vertical-align",
    Transition => "transition", TransitionProperty => "transition-property",
    TransitionDuration => "transition-duration", TransitionTimingFunction => "transition-timing-function",
    TransitionDelay => "transition-delay", TransitionBehavior => "transition-behavior",
    Animation => "animation", AnimationName => "animation-name", AnimationDuration => "animation-duration",
    AnimationTimingFunction => "animation-timing-function", AnimationDelay => "animation-delay",
    AnimationIterationCount => "animation-iteration-count", AnimationDirection => "animation-direction",
    AnimationFillMode => "animation-fill-mode", AnimationPlayState => "animation-play-state",
    Content => "content", ListStyle => "list-style", ListStyleType => "list-style-type",
    ScrollbarWidth => "scrollbar-width", ScrollbarColor => "scrollbar-color",
    ScrollBehavior => "scroll-behavior", Appearance => "appearance",
    Resize => "resize", TouchAction => "touch-action",
}

pub fn is_custom_name(name: &str) -> bool {
    name.starts_with("--")
}

// ---------------------------------------------------------------------------
// Stylesheet parsing
// ---------------------------------------------------------------------------

pub fn parse_stylesheet(text: &str, base_order: u32) -> Stylesheet {
    let rules = parse_rules_top(text, base_order);
    Stylesheet { rules }
}

/// Parse an inline `style="..."` attribute body into declarations.
pub fn parse_inline_style(text: &str) -> Vec<Declaration> {
    let mut parser = Parser::new(text);
    let mut bp = BodyParser {
        order: u32::MAX,
        declarations_only: true,
    };
    let mut decls = Vec::new();
    let mut body = cssparser::RuleBodyParser::new(&mut parser, &mut bp);
    while let Some(item) = body.next() {
        if let Ok(BodyItem::Decl(d)) = item {
            decls.push(d);
        }
    }
    decls
}

fn parse_rules_top(text: &str, base_order: u32) -> Vec<Rule> {
    let mut parser = Parser::new(text);
    let mut rules = Vec::new();
    let order = Cell::new(base_order);
    let mut lp = TopLevelParser { order: order.get() };
    let mut it = cssparser::StyleSheetParser::new(&mut parser, &mut lp);
    while let Some(item) = it.next() {
        match item {
            Ok(rule) => {
                order.set(order.get() + 1);
                rules.push(rule);
            }
            Err(_) => {} // invalid rule: skipped per CSS error recovery
        }
    }
    rules
}

/// After a rule fails to parse, skip over its source text.
fn skip_one_rule(parser: &mut Parser) {
    if let Err(_) = parser.next_including_whitespace_and_comments() {
        return;
    }
    loop {
        match parser.next_including_whitespace_and_comments() {
            Ok(tok) => match tok {
                cssparser::Token::CurlyBracketBlock
                | cssparser::Token::SquareBracketBlock
                | cssparser::Token::ParenthesisBlock => {
                    let _ = parser.parse_nested_block(|_| Ok::<(), cssparser::ParseError<()>>(()));
                    return;
                }
                cssparser::Token::Semicolon => return,
                _ => {}
            },
            Err(_) => return,
        }
    }
}

enum AtRulePrelude {
    Media(Vec<MediaQuery>),
    Keyframes(String),
    FontFace,
    Supports,
    Import(String),
    Layer(Vec<String>),
    Ignored,
}

/// Item type yielded inside rule bodies (declarations, nested rules, at-rules).
enum BodyItem {
    Decl(Declaration),
    Rule(Rule),
}

struct BodyParser {
    order: u32,
    /// @keyframes/@font-face bodies contain declarations only.
    declarations_only: bool,
}

impl<'i> cssparser::DeclarationParser<'i> for BodyParser {
    type Declaration = BodyItem;
    type Error = ();

    fn parse_value(
        &mut self,
        name: cssparser::CowRcStr<'i>,
        input: &mut Parser<'i>,
        _declaration_start: &ParserState,
    ) -> Result<BodyItem, cssparser::ParseError<()>> {
        input.skip_whitespace();
        let start = input.position();
        while input.next_including_whitespace_and_comments().is_ok() {}
        let raw = input.slice_from(start).trim().to_string();
        let (raw, important) = split_important(&raw);
        let prop = if is_custom_name(&name) {
            PropertyId::Custom(name.to_string())
        } else {
            PropertyId::from_name(&name.to_ascii_lowercase())
                .ok_or_else(|| cssparser::ParseError::custom(()))?
        };
        Ok(BodyItem::Decl(Declaration {
            prop,
            raw: raw.into(),
            important,
            order: self.order,
        }))
    }
}

impl<'i> cssparser::QualifiedRuleParser<'i> for BodyParser {
    type Prelude = SelectorList<Selectors>;
    type QualifiedRule = BodyItem;
    type Error = ();

    fn parse_prelude(
        &mut self,
        input: &mut Parser<'i>,
    ) -> Result<Self::Prelude, cssparser::ParseError<()>> {
        if self.declarations_only {
            return Err(cssparser::ParseError::custom(()));
        }
        input.skip_whitespace();
        let start = input.position();
        while input.next_including_whitespace_and_comments().is_ok() {}
        let text = input.slice_from(start).trim();
        parse_selector_list(text).ok_or_else(|| cssparser::ParseError::custom(()))
    }

    fn parse_block(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<Self::QualifiedRule, cssparser::ParseError<()>> {
        let specificities = prelude.slice().iter().map(|s| s.specificity()).collect();
        let (decls, nested) = parse_body(input, self.order, false);
        Ok(BodyItem::Rule(Rule::Style(StyleRule {
            selectors: prelude,
            specificities,
            decls,
            nested,
        })))
    }
}

impl<'i> cssparser::AtRuleParser<'i> for BodyParser {
    type Prelude = AtRulePrelude;
    type AtRule = BodyItem;
    type Error = ();

    fn parse_prelude(
        &mut self,
        name: cssparser::CowRcStr<'i>,
        input: &mut Parser<'i>,
    ) -> Result<Self::Prelude, cssparser::ParseError<()>> {
        parse_at_prelude(&name, input)
    }

    fn rule_without_block(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
    ) -> Result<Self::AtRule, ()> {
        match prelude {
            AtRulePrelude::Ignored => Ok(BodyItem::Rule(Rule::Group(Vec::new()))),
            AtRulePrelude::Import(src) => Ok(BodyItem::Rule(Rule::Import(src))),
            AtRulePrelude::Layer(names) => Ok(BodyItem::Rule(Rule::LayerDecl(names))),
            _ => Err(()),
        }
    }

    fn parse_block(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<Self::AtRule, cssparser::ParseError<()>> {
        let order = self.order;
        let rule = match prelude {
            AtRulePrelude::Media(queries) => {
                let rules = parse_rules_in_block(input, order);
                Rule::Media(MediaRule { queries, rules })
            }
            AtRulePrelude::Keyframes(name) => {
                Rule::Keyframes(parse_keyframes_body(input, &name, order))
            }
            AtRulePrelude::FontFace => Rule::FontFace(parse_font_face_body(input, order)),
            AtRulePrelude::Supports => {
                let rules = parse_rules_in_block(input, order);
                Rule::Group(rules)
            }
            AtRulePrelude::Layer(mut names) => {
                if names.len() == 1 {
                    let path = std::mem::take(&mut names);
                    Rule::Layer {
                        path,
                        rules: parse_rules_in_block(input, order),
                    }
                } else {
                    Rule::LayerDecl(names)
                }
            }
            _ => Rule::Group(Vec::new()),
        };
        Ok(BodyItem::Rule(rule))
    }
}

impl<'i> cssparser::RuleBodyItemParser<'i, BodyItem, ()> for BodyParser {
    fn parse_declarations(&self) -> bool {
        true
    }
    fn parse_qualified(&self) -> bool {
        !self.declarations_only
    }
}

struct TopLevelParser {
    order: u32,
}

impl<'i> cssparser::QualifiedRuleParser<'i> for TopLevelParser {
    type Prelude = SelectorList<Selectors>;
    type QualifiedRule = Rule;
    type Error = ();

    fn parse_prelude(
        &mut self,
        input: &mut Parser<'i>,
    ) -> Result<Self::Prelude, cssparser::ParseError<()>> {
        input.skip_whitespace();
        let start = input.position();
        while input.next_including_whitespace_and_comments().is_ok() {}
        let text = input.slice_from(start).trim();
        parse_selector_list(text).ok_or_else(|| cssparser::ParseError::custom(()))
    }

    fn parse_block(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<Self::QualifiedRule, cssparser::ParseError<()>> {
        let specificities = prelude.slice().iter().map(|s| s.specificity()).collect();
        let (decls, nested) = parse_body(input, self.order, false);
        Ok(Rule::Style(StyleRule {
            selectors: prelude,
            specificities,
            decls,
            nested,
        }))
    }
}

impl<'i> cssparser::AtRuleParser<'i> for TopLevelParser {
    type Prelude = AtRulePrelude;
    type AtRule = Rule;
    type Error = ();

    fn parse_prelude(
        &mut self,
        name: cssparser::CowRcStr<'i>,
        input: &mut Parser<'i>,
    ) -> Result<Self::Prelude, cssparser::ParseError<()>> {
        parse_at_prelude(&name, input)
    }

    fn rule_without_block(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
    ) -> Result<Self::AtRule, ()> {
        match prelude {
            AtRulePrelude::Import(src) => Ok(Rule::Import(src)),
            AtRulePrelude::Layer(names) => Ok(Rule::LayerDecl(names)),
            _ => Ok(Rule::Group(Vec::new())),
        }
    }

    fn parse_block(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<Self::AtRule, cssparser::ParseError<()>> {
        let order = self.order;
        Ok(match prelude {
            AtRulePrelude::Media(queries) => {
                let rules = parse_rules_in_block(input, order);
                Rule::Media(MediaRule { queries, rules })
            }
            AtRulePrelude::Keyframes(name) => {
                Rule::Keyframes(parse_keyframes_body(input, &name, order))
            }
            AtRulePrelude::FontFace => Rule::FontFace(parse_font_face_body(input, order)),
            AtRulePrelude::Supports => {
                let rules = parse_rules_in_block(input, order);
                Rule::Group(rules)
            }
            AtRulePrelude::Layer(mut names) => {
                if names.len() == 1 {
                    let path = std::mem::take(&mut names);
                    Rule::Layer {
                        path,
                        rules: parse_rules_in_block(input, order),
                    }
                } else {
                    Rule::LayerDecl(names)
                }
            }
            _ => Rule::Group(Vec::new()),
        })
    }
}

fn parse_at_prelude(
    name: &str,
    input: &mut Parser,
) -> Result<AtRulePrelude, cssparser::ParseError<()>> {
    match name.to_ascii_lowercase().as_str() {
        "media" => {
            let queries = parse_media_query_list(input)?;
            Ok(AtRulePrelude::Media(queries))
        }
        "keyframes" | "-webkit-keyframes" => {
            // The prelude input is delimited before '{': consume it fully
            // (cssparser requires that) and keep the last identifier.
            let mut name = String::new();
            while let Ok(tok) = input.next_including_whitespace_and_comments() {
                if let cssparser::Token::Ident(ref i) = tok {
                    name = i.to_string();
                }
            }
            if name.is_empty() {
                return Err(cssparser::ParseError::custom(()));
            }
            Ok(AtRulePrelude::Keyframes(name))
        }
        "font-face" => Ok(AtRulePrelude::FontFace),
        "supports" => Ok(AtRulePrelude::Supports),
        "import" => {
            // url("...") | url(...) | "..." — embedder resolves synchronously.
            let mut src = String::new();
            input.skip_whitespace();
            if let Ok(tok) = input.next() {
                match tok {
                    cssparser::Token::Function(ref f) if f.eq_ignore_ascii_case("url") => {
                        let _ = input.parse_nested_block(|inner| {
                            inner.skip_whitespace();
                            if let Ok(cssparser::Token::UnquotedUrl(u)) = inner.next() {
                                src = u.to_string();
                            }
                            Ok::<(), cssparser::ParseError<()>>(())
                        });
                    }
                    // cssparser tokenizes bare url(...) as one UnquotedUrl.
                    cssparser::Token::UnquotedUrl(u) => {
                        src = u.to_string();
                    }
                    cssparser::Token::QuotedString(u) => {
                        src = u.to_string();
                    }
                    _ => {}
                }
            }
            Ok(AtRulePrelude::Import(src))
        }
        "layer" => {
            // Layer names before the block (or end for the statement form).
            let mut names: Vec<String> = Vec::new();
            loop {
                input.skip_whitespace();
                match input.next_including_whitespace_and_comments() {
                    Ok(cssparser::Token::Ident(i)) => names.push(i.to_string()),
                    Ok(cssparser::Token::Comma) => continue,
                    _ => break,
                }
            }
            Ok(AtRulePrelude::Layer(names))
        }
        _ => Ok(AtRulePrelude::Ignored),
    }
}

/// Parse declarations + nested rules inside a block. Returns (decls, nested rules).
fn parse_body(
    input: &mut Parser,
    order: u32,
    declarations_only: bool,
) -> (Vec<Declaration>, Vec<Rule>) {
    let mut bp = BodyParser {
        order,
        declarations_only,
    };
    let mut decls = Vec::new();
    let mut nested = Vec::new();
    let mut body = cssparser::RuleBodyParser::new(input, &mut bp);
    while let Some(item) = body.next() {
        if let Ok(item) = item {
            match item {
                BodyItem::Decl(d) => decls.push(d),
                BodyItem::Rule(r) => nested.push(r),
            }
        }
    }
    (decls, nested)
}

fn parse_rules_in_block(input: &mut Parser, order: u32) -> Vec<Rule> {
    let (decls, nested) = parse_body(input, order, false);
    // Declarations at a rules-only level are dropped (per CSS spec, invalid there).
    let _ = decls;
    nested
}

fn parse_keyframes_body(input: &mut Parser, name: &str, order: u32) -> KeyframesRule {
    let mut frames = Vec::new();
    loop {
        input.skip_whitespace();
        if input.is_exhausted() {
            break;
        }
        // Frame selector list: "from | to | <percentage>" possibly comma separated.
        let mut offsets = Vec::new();
        loop {
            input.skip_whitespace();
            let before = input.state();
            let ok = (|| -> Option<f32> {
                match input.next().ok()? {
                    cssparser::Token::Ident(ref id) if id.eq_ignore_ascii_case("from") => Some(0.0),
                    cssparser::Token::Ident(ref id) if id.eq_ignore_ascii_case("to") => Some(1.0),
                    cssparser::Token::Percentage { unit_value, .. } => {
                        Some((*unit_value as f32 / 100.0).clamp(0.0, 1.0))
                    }
                    _ => None,
                }
            })();
            match ok {
                Some(off) => offsets.push(off),
                None => {
                    input.reset(&before);
                    break;
                }
            }
            input.skip_whitespace();
            if input.try_parse(|p| p.expect_comma()).is_ok() {
                continue; // another frame selector follows
            } else {
                break; // end of selector list; '{' follows
            }
        }
        if offsets.is_empty() {
            // Unexpected token: skip to block end.
            skip_one_rule(input);
            continue;
        }
        input.skip_whitespace();
        // Parse the frame block.
        let mut decls = Vec::new();
        let brace = input.expect_curly_bracket_block();
        if brace.is_err() {
            break;
        }
        let _ = input.parse_nested_block(|inner| {
            let (d, _) = parse_body(inner, order, true);
            decls = d;
            Ok::<(), cssparser::ParseError<()>>(())
        });
        // Per-keyframe easing: `animation-timing-function` inside the frame.
        let mut easing = None;
        decls.retain(|d| {
            if d.prop == PropertyId::AnimationTimingFunction {
                easing = Some(crate::decl::parse_easing(&d.raw));
                false
            } else {
                true
            }
        });
        for off in offsets {
            frames.push(Keyframe {
                offset: off,
                easing: easing.clone(),
                decls: decls.clone(),
            });
        }
    }
    KeyframesRule {
        name: name.to_string(),
        frames,
    }
}

fn parse_font_face_body(input: &mut Parser, order: u32) -> FontFace {
    let (decls, _) = parse_body(input, order, true);
    let mut face = FontFace {
        family: String::new(),
        src: String::new(),
        weight: None,
        style: None,
    };
    for d in decls {
        let v = d
            .raw
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .to_string();
        match d.prop {
            PropertyId::Custom(ref c) if c == "--x" => {}
            _ => {}
        }
        match d.prop.name() {
            "font-family" => face.family = v.trim_matches('"').trim_matches('\'').to_string(),
            "src" => face.src = extract_url(&v),
            "font-weight" => {
                face.weight = v
                    .split_whitespace()
                    .next()
                    .and_then(|w| w.parse::<f32>().ok())
            }
            "font-style" => face.style = Some(v),
            _ => {}
        }
    }
    face
}

fn extract_url(v: &str) -> String {
    if let Some(i) = v.find("url(") {
        let rest = &v[i + 4..];
        if let Some(end) = rest.find(')') {
            return rest[..end]
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .to_string();
        }
    }
    String::new()
}

/// Split a trailing `!important` off a raw declaration value.
fn split_important(raw: &str) -> (String, bool) {
    let mut parser = Parser::new(raw);
    let mut important = false;
    // Parse tokens until we can try !important at the end.
    let mut consumed = 0usize;
    let _ = parser.parse_entirely(|p| {
        while p.next_including_whitespace_and_comments().is_ok() {
            consumed += 1;
        }
        Ok::<(), cssparser::ParseError<()>>(())
    });
    // Cheap textual check on the trimmed value (raw is a slice of the source,
    // so "!important" can only appear as the trailing token sequence).
    let t = raw.trim_end();
    if t.to_ascii_lowercase().ends_with("!important") {
        important = true;
        let mut cut = t[..t.len() - "!important".len()].trim_end();
        if cut.ends_with('!') {
            cut = &cut[..cut.len() - 1];
        }
        return (cut.to_string(), important);
    }
    (t.to_string(), important)
}

// ---------------------------------------------------------------------------
// Media queries
// ---------------------------------------------------------------------------

fn parse_media_query_list(
    input: &mut Parser,
) -> Result<Vec<MediaQuery>, cssparser::ParseError<()>> {
    let mut queries: Vec<MediaQuery> = Vec::new();
    let mut current: Option<MediaQuery> = None;
    let mut query_negated = false;
    loop {
        input.skip_whitespace();
        if input.is_exhausted() {
            break;
        }
        let tok = match input.next_including_whitespace_and_comments() {
            Ok(t) => t,
            Err(_) => break,
        };
        eprintln!(
            "MQ tok kind: {}",
            match &tok {
                cssparser::Token::ParenthesisBlock => "PAREN",
                cssparser::Token::Comma => "COMMA",
                cssparser::Token::Ident(_) => "IDENT",
                _ => "OTHER",
            }
        );
        match tok {
            cssparser::Token::Comma => {
                if let Some(q) = current.take() {
                    queries.push(MediaQuery {
                        negated: query_negated,
                        features: q.features,
                    });
                }
                query_negated = false;
            }
            cssparser::Token::Ident(ref id) => match id.to_ascii_lowercase().as_str() {
                "not" => query_negated = true,
                "and" => {}
                "only" | "screen" | "all" | "print" => {}
                _ => {}
            },
            cssparser::Token::ParenthesisBlock => {
                let _ = input.parse_nested_block(|inner| {
                    if let Some(f) = parse_media_feature(inner) {
                        eprintln!("MQ feature ok: {:?}", f.kind);
                        let q = current.get_or_insert_with(|| MediaQuery {
                            negated: false,
                            features: Vec::new(),
                        });
                        q.features.push(f);
                    }
                    Ok::<(), cssparser::ParseError<()>>(())
                });
            }
            _ => {}
        }
    }
    if let Some(q) = current {
        queries.push(MediaQuery {
            negated: query_negated,
            features: q.features,
        });
    }
    Ok(queries)
}

/// Parse one `(feature...)` test; supports `min-/max-` prefixes, the modern
/// range syntax `(width >= 600px)` / `(600px <= width <= 900px)`, ratios
/// (`16/9`) and resolution units.
fn parse_media_feature(inner: &mut Parser) -> Option<MediaFeature> {
    inner.skip_whitespace();

    // Range syntax: `<value> <= feature <= value` starts with a value.
    {
        let before = inner.state();
        if let Ok(tok) = inner.next_including_whitespace_and_comments() {
            let starts_with_value = matches!(
                tok,
                cssparser::Token::Dimension { .. } | cssparser::Token::Number { .. }
            );
            inner.reset(&before);
            if starts_with_value {
                return parse_media_feature_range(inner);
            }
        }
    }
    let name = match inner.next_including_whitespace_and_comments().ok()? {
        cssparser::Token::Ident(i) => i.to_ascii_lowercase(),
        _ => return None,
    };

    // Comparison operator after the feature name: `(width >= 600px)`.
    let after_name = inner.state();
    if let Ok(tok) = inner.next_including_whitespace_and_comments() {
        let op = match &tok {
            cssparser::Token::Delim('>') => {
                let mut neg = false;
                if let Ok(cssparser::Token::Delim('=')) =
                    inner.next_including_whitespace_and_comments()
                {
                    neg = true;
                }
                Some((">", neg))
            }
            cssparser::Token::Delim('<') => {
                let mut eq = false;
                if let Ok(cssparser::Token::Delim('=')) =
                    inner.next_including_whitespace_and_comments()
                {
                    eq = true;
                }
                Some(("<", eq))
            }
            cssparser::Token::Delim('=') => Some(("=", true)),
            _ => None,
        };
        if let Some((dir, eq)) = op {
            let v = parse_media_value(inner)?;
            return Some(media_constraint_from_cmp(&name, dir, eq, v));
        }
        inner.reset(&after_name);
    }
    let feature = match name.as_str() {
        "width" | "min-width" | "max-width" => MediaFeatureKind::Width,
        "height" | "min-height" | "max-height" => MediaFeatureKind::Height,
        "orientation" => MediaFeatureKind::Orientation,
        "aspect-ratio" | "min-aspect-ratio" | "max-aspect-ratio" => MediaFeatureKind::AspectRatio,
        "prefers-color-scheme" => MediaFeatureKind::ColorScheme,
        "prefers-reduced-motion" => MediaFeatureKind::ReducedMotion,
        "resolution" | "min-resolution" | "max-resolution" => MediaFeatureKind::Resolution,
        _ => return None,
    };
    // Skip the `:` between feature name and value (min-/max- forms included).
    inner.skip_whitespace();
    let _ = inner.try_parse(|p| p.expect_colon());
    let constraint = if name.starts_with("min-") {
        Some(MediaConstraint::Min(parse_media_value(inner)?))
    } else if name.starts_with("max-") {
        Some(MediaConstraint::Max(parse_media_value(inner)?))
    } else if inner.is_exhausted() {
        // Bare feature (presence-only).
        None
    } else {
        Some(MediaConstraint::Exact(parse_media_value(inner)?))
    };
    Some(MediaFeature {
        kind: feature,
        constraint,
    })
}

fn parse_media_feature_range(inner: &mut Parser) -> Option<MediaFeature> {
    // <value> <op> feature [ <op> <value> ]
    let lo = parse_media_value(inner)?;
    inner.skip_whitespace();
    let first_op = match inner.next_including_whitespace_and_comments().ok()? {
        cssparser::Token::Delim('<') => '<',
        cssparser::Token::Delim('>') => '>',
        _ => return None,
    };
    let first_eq = inner
        .next_including_whitespace_and_comments()
        .ok()
        .map(|t| matches!(t, cssparser::Token::Delim('=')))
        .unwrap_or(false);
    inner.skip_whitespace();
    let name = match inner.next_including_whitespace_and_comments().ok()? {
        cssparser::Token::Ident(i) => i.to_ascii_lowercase(),
        _ => return None,
    };

    let kind = match name.as_str() {
        "width" => MediaFeatureKind::Width,
        "height" => MediaFeatureKind::Height,
        "aspect-ratio" => MediaFeatureKind::AspectRatio,
        "resolution" => MediaFeatureKind::Resolution,
        _ => return None,
    };
    let constraint = if first_op == '<' {
        // value <= width  →  width >= value
        MediaConstraint::Min(lo)
    } else {
        MediaConstraint::Max(lo)
    };
    let _ = first_eq;
    Some(MediaFeature {
        kind,
        constraint: Some(constraint),
    })
}

fn media_constraint_from_cmp(name: &str, dir: &str, eq: bool, v: MediaValue) -> MediaFeature {
    let kind = match name {
        "width" | "min-width" | "max-width" => MediaFeatureKind::Width,
        "height" | "min-height" | "max-height" => MediaFeatureKind::Height,
        "aspect-ratio" => MediaFeatureKind::AspectRatio,
        "resolution" => MediaFeatureKind::Resolution,
        _ => MediaFeatureKind::Width,
    };
    let constraint = match (dir, eq) {
        (">", true) => MediaConstraint::Min(v),
        (">", false) => MediaConstraint::Min(exclusive(v)),
        ("<", true) => MediaConstraint::Max(v),
        ("<", false) => MediaConstraint::Max(exclusive(v)),
        _ => MediaConstraint::Exact(v),
    };
    MediaFeature {
        kind,
        constraint: Some(constraint),
    }
}

/// Approximate `(width > 600px)` by nudging the bound.
fn exclusive(v: MediaValue) -> MediaValue {
    match v {
        MediaValue::Length(Length::Px(px)) => MediaValue::Length(Length::Px(px + 0.01)),
        MediaValue::Ratio(r) => MediaValue::Ratio(r + 0.0001),
        MediaValue::Resolution(r) => MediaValue::Resolution(r + 0.0001),
        other => other,
    }
}

fn parse_media_value(inner: &mut Parser) -> Option<MediaValue> {
    inner.skip_whitespace();
    // Extract owned token data first (cssparser tokens borrow the parser).
    enum Val {
        Dim(f32, String),
        Num(f32),
        Kw(String),
    }
    let val = {
        let tok = inner.next().ok()?;
        match tok {
            cssparser::Token::Dimension { value, unit, .. } => {
                Val::Dim(*value as f32, unit.to_ascii_lowercase())
            }
            cssparser::Token::Number { value, .. } => Val::Num(*value as f32),
            cssparser::Token::Ident(i) => Val::Kw(i.to_ascii_lowercase()),
            _ => return None,
        }
    };
    Some(match val {
        Val::Dim(v, u) => match u.as_str() {
            "px" => MediaValue::Length(Length::Px(v)),
            "em" => MediaValue::Length(Length::Px(v * 16.0)),
            "rem" => MediaValue::Length(Length::Px(v * 16.0)),
            "dpi" => MediaValue::Resolution(v / 96.0),
            "dpcm" => MediaValue::Resolution(v * 96.0 / 2.54),
            "dppx" | "x" => MediaValue::Resolution(v),
            _ => MediaValue::Length(Length::Px(v)),
        },
        Val::Num(v) => {
            // Ratio form: `16/9`.
            let before = inner.state();
            let mut denom: Option<f32> = None;
            if let Ok(cssparser::Token::Delim('/')) = inner.next() {
                if let Ok(cssparser::Token::Number { value, .. }) = inner.next() {
                    let d = *value as f32;
                    if d != 0.0 {
                        denom = Some(d);
                    }
                }
            }
            if let Some(d) = denom {
                return Some(MediaValue::Ratio(v / d));
            }
            inner.reset(&before);
            MediaValue::Ratio(v)
        }
        Val::Kw(k) => MediaValue::Keyword(k),
    })
}

/// Depth-first walk over all rules (including media/supports/layer groups).
pub fn walk_rules<'a>(rules: &'a [Rule], f: &mut dyn FnMut(&'a Rule)) {
    for r in rules {
        f(r);
        match r {
            Rule::Media(m) => walk_rules(&m.rules, f),
            Rule::Group(inner) => walk_rules(inner, f),
            Rule::Layer { rules, .. } => walk_rules(rules, f),
            _ => {}
        }
    }
}
