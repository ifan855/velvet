//! Text: parley integration (shaping, line breaking, bidi, per-run styling)
//! feeding vello glyphs.

use crate::style::ComputedStyle;
use crate::style::TextAlign as VTextAlign;
use crate::style::TextTransform as VTextTransform;
use crate::style::WhiteSpace as VWhiteSpace;
use crate::values::VAlign;
use parley::StyleProperty;
use std::sync::Arc;

/// Brush type satisfying parley::Brush (needs Default).
#[derive(Clone, PartialEq, Debug)]
pub struct TextBrush(pub peniko::Color);

impl Default for TextBrush {
    fn default() -> Self {
        TextBrush(peniko::Color::from_rgba8(0, 0, 0, 1))
    }
}
pub type TextLayout = parley::Layout<TextBrush>;

pub struct TextEngine {
    pub font_cx: parley::FontContext,
    pub layout_cx: parley::LayoutContext<TextBrush>,
    /// First non-generic family ever registered — the last-resort fallback so
    /// pages referencing only generic families still resolve to a bundled
    /// font (without this, `font-family: sans-serif` text renders zero-width
    /// on platforms where fontique has no system fonts to resolve through,
    /// e.g. Android).
    first_family: Option<String>,
}

impl Default for TextEngine {
    fn default() -> Self {
        Self::new()
    }
}

/// The CSS generic family keyword matching `family`, if any.
fn generic_family_of(family: &str) -> Option<fontique::GenericFamily> {
    use fontique::GenericFamily as G;
    let f = family.trim().to_ascii_lowercase();
    Some(match f.as_str() {
        "serif" => G::Serif,
        "sans-serif" => G::SansSerif,
        "monospace" => G::Monospace,
        "cursive" => G::Cursive,
        "fantasy" => G::Fantasy,
        "system-ui" | "-apple-system" => G::UiSansSerif,
        "ui-serif" => G::UiSerif,
        "ui-monospace" => G::UiMonospace,
        _ => return None,
    })
}

impl TextEngine {
    pub fn new() -> Self {
        TextEngine {
            font_cx: parley::FontContext::new(),
            layout_cx: parley::LayoutContext::new(),
            first_family: None,
        }
    }

    /// Register a font blob (family name taken from the font metadata).
    pub fn register_font(&mut self, bytes: Vec<u8>) -> bool {
        let blob: peniko::Blob<u8> = peniko::Blob::new(Arc::new(bytes));
        let registered = self.font_cx.collection.register_fonts(blob, None);
        let mut any = false;
        for (fid, _infos) in &registered {
            any = true;
            let name = self
                .font_cx
                .collection
                .family_name(*fid)
                .unwrap_or_default()
                .to_string();
            // A font registered under a generic name stands in for it.
            if let Some(g) = generic_family_of(&name) {
                self.font_cx
                    .collection
                    .append_generic_families(g, std::iter::once(*fid));
            }
            if self.first_family.is_none() && generic_family_of(&name).is_none() {
                self.first_family = Some(name);
            }
        }
        any
    }

    /// Register a font blob with a family override (for @font-face).
    pub fn register_font_as(&mut self, bytes: Vec<u8>, family: &str, weight: Option<f32>) -> bool {
        use fontique::FontInfoOverride;
        let blob: peniko::Blob<u8> = peniko::Blob::new(Arc::new(bytes));
        let override_ = FontInfoOverride {
            family_name: Some(family),
            weight: weight.map(fontique::FontWeight::new),
            ..Default::default()
        };
        let registered = self
            .font_cx
            .collection
            .register_fonts(blob, Some(override_));
        let mut any = false;
        for (fid, _) in &registered {
            any = true;
            // Bind the CSS generic keyword to this family so `font-family:
            // sans-serif` (and friends) resolve even when fontique has no
            // platform fonts to route the generic through. Registering a
            // family *named* "sans-serif" alone does not do this — fontique
            // resolves generics through its generic-family map, not by name.
            if let Some(g) = generic_family_of(family) {
                self.font_cx
                    .collection
                    .append_generic_families(g, std::iter::once(*fid));
            }
        }
        if self.first_family.is_none() && generic_family_of(family).is_none() {
            self.first_family = Some(family.to_string());
        }
        any
    }

    /// Build a laid-out paragraph for `text` with the given computed style.
    pub fn build_layout(
        &mut self,
        text: &str,
        style: &ComputedStyle,
        scale: f32,
        max_advance: Option<f32>,
    ) -> TextLayout {
        self.build_layout_runs(
            style,
            &[(text.to_string(), style.clone())],
            scale,
            max_advance,
        )
    }

    /// Build a laid-out paragraph from styled runs: `(text, style)` pairs.
    /// The first run's style provides paragraph-level defaults (white-space,
    /// alignment, line-height); each run contributes its own text properties.
    pub fn build_layout_runs(
        &mut self,
        base: &ComputedStyle,
        runs: &[(String, ComputedStyle)],
        scale: f32,
        max_advance: Option<f32>,
    ) -> TextLayout {
        let text: String = runs.iter().map(|(t, _)| t.as_str()).collect();
        let text = apply_text_transform(&text, base.text_transform);
        let mut builder = self
            .layout_cx
            .ranged_builder(&mut self.font_cx, &text, scale, true);
        // font-family: CSS-format source list (generics parsed by parlance).
        // The first registered family is appended as the last-resort fallback:
        // when the author list resolves to nothing (e.g. a generic keyword
        // with no bound alias and no platform fonts), the text would otherwise
        // be shaped with zero width — invisible text — instead of falling
        // back to the bundled font.
        let mut families: Vec<String> = if base.font_family.is_empty() {
            vec!["sans-serif".to_string()]
        } else {
            base.font_family.clone()
        };
        if let Some(fallback) = &self.first_family {
            let has_it = families.iter().any(|f| f.eq_ignore_ascii_case(fallback));
            if !has_it {
                families.push(fallback.clone());
            }
        }
        let family_src = families.join(", ");
        builder.push_default(StyleProperty::FontFamily(parlance::FontFamily::Source(
            std::borrow::Cow::Owned(family_src),
        )));
        builder.push_default(StyleProperty::FontSize(base.font_size * scale));
        builder.push_default(StyleProperty::FontWeight(parley::FontWeight::new(
            base.font_weight,
        )));
        if base.font_style_italic {
            builder.push_default(StyleProperty::FontStyle(parley::FontStyle::Italic));
        }
        builder.push_default(StyleProperty::Brush(TextBrush(base.color)));
        builder.push_default(StyleProperty::LineHeight(match base.line_height {
            crate::values::LineHeight::Normal => parley::LineHeight::FontSizeRelative(1.2),
            crate::values::LineHeight::Factor(f) => parley::LineHeight::FontSizeRelative(f),
            crate::values::LineHeight::Px(v) => parley::LineHeight::Absolute(v * scale),
        }));
        if base.letter_spacing != 0.0 {
            builder.push_default(StyleProperty::LetterSpacing(base.letter_spacing * scale));
        }
        if base.word_spacing != 0.0 {
            builder.push_default(StyleProperty::WordSpacing(base.word_spacing * scale));
        }
        push_wrap_props(&mut builder, base);
        if base.direction_rtl {
            builder.set_base_direction(parley::BaseDirection::Rtl);
        }

        // Per-run overrides.
        let mut byte_off = 0usize;
        for (run_text, st) in runs {
            let end = byte_off + run_text.len();
            if end > byte_off {
                push_run_props(&mut builder, base, st, scale, byte_off..end);
            }
            byte_off = end;
        }

        let mut layout: TextLayout = builder.build(&text);
        layout.set_alignment(
            match base.text_align {
                VTextAlign::Center => parley::Alignment::Center,
                VTextAlign::Right => parley::Alignment::End,
                VTextAlign::Justify => parley::Alignment::Justify,
                _ => parley::Alignment::Start,
            },
            parley::AlignmentOptions::default(),
        );
        layout.break_all_lines(max_advance.map(|w| w * scale));
        layout
    }

    /// Intrinsic width for shrink-to-fit (max line width when unconstrained).
    pub fn measure_width(&mut self, text: &str, style: &ComputedStyle, scale: f32) -> f32 {
        let layout = self.build_layout(text, style, scale, None);
        layout.width() / scale
    }

    /// Like `build_layout_runs`, but truncates with a trailing `…` when the
    /// single-line content exceeds `max_advance` (`text-overflow: ellipsis`).
    /// Only meaningful with `white-space: nowrap`-style single-line text.
    pub fn build_layout_runs_ellipsis(
        &mut self,
        base: &ComputedStyle,
        runs: &[(String, ComputedStyle)],
        scale: f32,
        max_advance: f32,
    ) -> TextLayout {
        let layout = self.build_layout_runs(base, runs, scale, Some(max_advance));
        if layout.width() <= max_advance * scale {
            return layout;
        }
        // Binary search on the character cut, keeping runs' styles on the
        // first cut and the ellipsis on the base style.
        let full: String = runs.iter().map(|(t, _)| t.as_str()).collect();
        let total_chars = full.chars().count();
        let mut lo = 0usize;
        let mut hi = total_chars;
        let mut best: Option<TextLayout> = None;
        for _ in 0..12 {
            if lo >= hi {
                break;
            }
            let mid = (lo + hi) / 2;
            let mut cut: String = full.chars().take(mid).collect();
            cut.push('…');
            let ell_runs = vec![(cut, base.clone())];
            let l = self.build_layout_runs(base, &ell_runs, scale, Some(max_advance));
            if l.width() <= max_advance * scale {
                best = Some(l);
                lo = mid + 1;
            } else {
                if mid == 0 {
                    break;
                }
                hi = mid;
            }
        }
        best.unwrap_or_else(|| {
            let ell_runs = vec![("…".to_string(), base.clone())];
            self.build_layout_runs(base, &ell_runs, scale, Some(max_advance))
        })
    }
}

fn push_wrap_props(builder: &mut parley::RangedBuilder<'_, TextBrush>, style: &ComputedStyle) {
    match style.white_space {
        VWhiteSpace::Nowrap => {
            builder.push_default(StyleProperty::WhiteSpaceCollapse(
                parley::WhiteSpaceCollapse::Collapse,
            ));
            builder.push_default(StyleProperty::TextWrapMode(parley::TextWrapMode::NoWrap));
        }
        VWhiteSpace::Pre => {
            builder.push_default(StyleProperty::WhiteSpaceCollapse(
                parley::WhiteSpaceCollapse::Preserve,
            ));
            builder.push_default(StyleProperty::TextWrapMode(parley::TextWrapMode::NoWrap));
        }
        VWhiteSpace::PreWrap => {
            builder.push_default(StyleProperty::WhiteSpaceCollapse(
                parley::WhiteSpaceCollapse::Preserve,
            ));
            builder.push_default(StyleProperty::TextWrapMode(parley::TextWrapMode::Wrap));
        }
        VWhiteSpace::PreLine => {
            builder.push_default(StyleProperty::WhiteSpaceCollapse(
                parley::WhiteSpaceCollapse::PreserveBreaks,
            ));
        }
        VWhiteSpace::Normal => {
            builder.push_default(StyleProperty::WhiteSpaceCollapse(
                parley::WhiteSpaceCollapse::Collapse,
            ));
        }
    }
    if style.overflow_wrap_break {
        builder.push_default(StyleProperty::OverflowWrap(parley::OverflowWrap::Anywhere));
    }
}

/// Push style properties of one inline run, overriding the paragraph base.
fn push_run_props(
    builder: &mut parley::RangedBuilder<'_, TextBrush>,
    base: &ComputedStyle,
    st: &ComputedStyle,
    scale: f32,
    range: std::ops::Range<usize>,
) {
    if st.color != base.color {
        builder.push(StyleProperty::Brush(TextBrush(st.color)), range.clone());
    }
    if st.font_weight != base.font_weight {
        builder.push(
            StyleProperty::FontWeight(parley::FontWeight::new(st.font_weight)),
            range.clone(),
        );
    }
    if st.font_style_italic != base.font_style_italic && st.font_style_italic {
        builder.push(
            StyleProperty::FontStyle(parley::FontStyle::Italic),
            range.clone(),
        );
    }
    if (st.font_size - base.font_size).abs() > f32::EPSILON {
        builder.push(StyleProperty::FontSize(st.font_size * scale), range.clone());
    }
    if st.underline != base.underline {
        builder.push(StyleProperty::Underline(st.underline), range.clone());
    }
    if st.line_through != base.line_through {
        builder.push(StyleProperty::Strikethrough(st.line_through), range.clone());
    }
    if st.underline_color != base.underline_color {
        builder.push(
            StyleProperty::UnderlineBrush(Some(TextBrush(st.underline_color))),
            range.clone(),
        );
    }
    if (st.letter_spacing - base.letter_spacing).abs() > f32::EPSILON {
        builder.push(
            StyleProperty::LetterSpacing(st.letter_spacing * scale),
            range.clone(),
        );
    }
    if (st.word_spacing - base.word_spacing).abs() > f32::EPSILON {
        builder.push(
            StyleProperty::WordSpacing(st.word_spacing * scale),
            range.clone(),
        );
    }
    if st.vertical_align != base.vertical_align {
        let va = match st.vertical_align {
            VAlign::Baseline => parley::VerticalAlign::BASELINE,
            VAlign::Sub => parley::VerticalAlign::SUB,
            VAlign::Super => parley::VerticalAlign::SUPER,
            VAlign::Top => parley::VerticalAlign::TOP,
            VAlign::Bottom => parley::VerticalAlign::BOTTOM,
            VAlign::Middle => parley::VerticalAlign::MIDDLE,
            VAlign::TextTop => parley::VerticalAlign::TEXT_TOP,
            VAlign::TextBottom => parley::VerticalAlign::TEXT_BOTTOM,
            VAlign::Shift(v) => parley::VerticalAlign::new(
                parley::AlignmentBaseline::Baseline,
                parley::BaselineShift::Length(v * scale),
            ),
        };
        builder.push(StyleProperty::VerticalAlign(va), range.clone());
    }
}

pub fn apply_text_transform(text: &str, t: VTextTransform) -> String {
    match t {
        VTextTransform::None => text.to_string(),
        VTextTransform::Uppercase => text.to_uppercase(),
        VTextTransform::Lowercase => text.to_lowercase(),
        VTextTransform::Capitalize => {
            let mut out = String::with_capacity(text.len());
            let mut cap = true;
            for c in text.chars() {
                if c.is_alphanumeric() {
                    if cap {
                        out.extend(c.to_uppercase());
                    } else {
                        out.push(c);
                    }
                    cap = false;
                } else {
                    if c.is_whitespace() {
                        cap = true;
                    }
                    out.push(c);
                }
            }
            out
        }
    }
}
