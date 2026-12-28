//! Text: parley integration (shaping, line breaking, bidi) feeding vello glyphs.

use crate::style::ComputedStyle;
use crate::style::TextAlign as VTextAlign;
use crate::style::TextTransform as VTextTransform;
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
}

impl Default for TextEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl TextEngine {
    pub fn new() -> Self {
        TextEngine {
            font_cx: parley::FontContext::new(),
            layout_cx: parley::LayoutContext::new(),
        }
    }

    /// Register a font blob (family name taken from the font metadata).
    pub fn register_font(&mut self, bytes: Vec<u8>) -> bool {
        let blob: peniko::Blob<u8> = peniko::Blob::new(Arc::new(bytes));
        !self
            .font_cx
            .collection
            .register_fonts(blob, None)
            .is_empty()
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
        !self
            .font_cx
            .collection
            .register_fonts(blob, Some(override_))
            .is_empty()
    }

    /// Build a laid-out paragraph for `text` with the given computed style.
    pub fn build_layout(
        &mut self,
        text: &str,
        style: &ComputedStyle,
        scale: f32,
        max_advance: Option<f32>,
    ) -> TextLayout {
        let text = apply_text_transform(text, style.text_transform);
        let mut builder = self
            .layout_cx
            .ranged_builder(&mut self.font_cx, &text, scale, true);
        // font-family: CSS-format source list (generics parsed by parlance).
        let family_src = if style.font_family.is_empty() {
            "sans-serif".to_string()
        } else {
            style.font_family.join(", ")
        };
        builder.push_default(StyleProperty::FontFamily(parlance::FontFamily::Source(
            std::borrow::Cow::Owned(family_src),
        )));
        builder.push_default(StyleProperty::FontSize(style.font_size * scale));
        builder.push_default(StyleProperty::FontWeight(parley::FontWeight::new(
            style.font_weight,
        )));
        if style.font_style_italic {
            builder.push_default(StyleProperty::FontStyle(parley::FontStyle::Italic));
        }
        builder.push_default(StyleProperty::Brush(TextBrush(style.color)));
        builder.push_default(StyleProperty::LineHeight(match style.line_height {
            crate::values::LineHeight::Normal => parley::LineHeight::FontSizeRelative(1.2),
            crate::values::LineHeight::Factor(f) => parley::LineHeight::FontSizeRelative(f),
            crate::values::LineHeight::Px(v) => parley::LineHeight::Absolute(v * scale),
        }));
        if style.letter_spacing != 0.0 {
            builder.push_default(StyleProperty::LetterSpacing(style.letter_spacing * scale));
        }
        if style.word_spacing != 0.0 {
            builder.push_default(StyleProperty::WordSpacing(style.word_spacing * scale));
        }
        match style.white_space {
            crate::style::WhiteSpace::Nowrap => {
                builder.push_default(StyleProperty::TextWrapMode(parley::TextWrapMode::NoWrap));
            }
            crate::style::WhiteSpace::Pre => {
                builder.push_default(StyleProperty::TextWrapMode(parley::TextWrapMode::NoWrap));
                builder.push_default(StyleProperty::OverflowWrap(parley::OverflowWrap::Anywhere));
            }
            _ => {}
        }
        if style.overflow_wrap_break {
            builder.push_default(StyleProperty::OverflowWrap(parley::OverflowWrap::Anywhere));
        }
        builder.push_default(StyleProperty::Underline(style.underline));
        let mut layout: TextLayout = builder.build(&text);
        layout.set_alignment(
            match style.text_align {
                VTextAlign::Center => parley::Alignment::Center,
                VTextAlign::Right => parley::Alignment::End,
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
