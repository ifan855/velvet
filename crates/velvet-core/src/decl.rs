//! Declaration value parsing: raw token strings → typed values.
//! Includes `var()` substitution, colors (via the `color` crate's CSS parser:
//! hex/named/rgb/hsl/lab/lch/oklab/oklch/color()), gradients (linear/radial/
//! conic with oklab interpolation), shadows, transforms, filters, grid tracks,
//! transitions and animations.

use crate::css::PropertyId;
use crate::values::*;
use cssparser::Parser;
use peniko::color::{ColorSpaceTag, Srgb};

/// Resolution environment for relative units and currentColor.
#[derive(Debug, Clone, Copy)]
pub struct ValueEnv {
    pub font_size: f32,
    pub root_font_size: f32,
    pub viewport_w: f32,
    pub viewport_h: f32,
    pub current_color: Option<Color>,
    /// Basis that bare percentages inside calc() resolve against
    /// (containing-block width is not known at cascade time; sizing uses the
    /// viewport width as an approximation, font contexts use the font size).
    pub pct_basis: f32,
}

impl Default for ValueEnv {
    fn default() -> Self {
        ValueEnv {
            font_size: 16.0,
            root_font_size: 16.0,
            viewport_w: 800.0,
            viewport_h: 600.0,
            current_color: None,
            pct_basis: 800.0,
        }
    }
}

// ---------------------------------------------------------------------------
// calc() / min() / max() / clamp()
// ---------------------------------------------------------------------------

/// Parse a full math expression (`calc(...)`, or bare `min()/max()/clamp()`)
/// and resolve it to a LenPct. Pure percentages stay percentages; everything
/// else resolves to px against `env`.
pub fn parse_math_fn(input: &mut Parser, env: &ValueEnv) -> Option<LenPct> {
    input.skip_whitespace();
    let name = match input.next().ok()? {
        cssparser::Token::Function(f) => f.to_ascii_lowercase(),
        _ => return None,
    };
    let expr = match name.as_str() {
        "calc" => input.parse_nested_block(|i| parse_math_expr(i, env, 0).map(Some)),
        "min" | "max" => {
            let is_min = name == "min";
            input.parse_nested_block(|i| {
                let mut acc = parse_math_expr(i, env, 0)?;
                loop {
                    i.skip_whitespace();
                    if i.is_exhausted() {
                        break;
                    }
                    if i.try_parse(|p| p.expect_comma()).is_err() {
                        break;
                    }
                    let v = parse_math_expr(i, env, 0)?;
                    acc = CalcExpr::new(if is_min {
                        CalcExpr::Min(acc.into(), v.into())
                    } else {
                        CalcExpr::Max(acc.into(), v.into())
                    });
                }
                Ok(Some(acc))
            })
        }
        "clamp" => input.parse_nested_block(|i| {
            let lo = parse_math_expr(i, env, 0)?;
            i.skip_whitespace();
            let _ = i.try_parse(|p| p.expect_comma());
            let val = parse_math_expr(i, env, 0)?;
            i.skip_whitespace();
            let _ = i.try_parse(|p| p.expect_comma());
            let hi = parse_math_expr(i, env, 0)?;
            Ok(Some(CalcExpr::new(CalcExpr::Max(
                lo.into(),
                CalcExpr::new(CalcExpr::Min(val.into(), hi.into())).into(),
            ))))
        }),
        _ => return None,
    }
    .ok()??;
    calc_to_lenpct(expr, env)
}

impl CalcExpr {
    fn new(e: CalcExpr) -> CalcExpr {
        // Constant-fold simple numeric leaves where possible.
        e
    }
}

fn calc_to_lenpct(e: CalcExpr, env: &ValueEnv) -> Option<LenPct> {
    if let Some(p) = e.as_pct() {
        return Some(LenPct::Pct(p));
    }
    // A percentage anywhere in a non-pure expression resolves against env.pct_basis.
    Some(LenPct::Px(e.eval(env.pct_basis)))
}

/// Parse the inside of a calc() expression into a symbolic tree.
fn parse_math_expr(
    input: &mut Parser,
    env: &ValueEnv,
    depth: u32,
) -> Result<CalcExpr, cssparser::ParseError<()>> {
    if depth > 16 {
        return Err(cssparser::ParseError::custom(()));
    }
    let mut acc = parse_math_term(input, env, depth)?;
    loop {
        input.skip_whitespace();
        let before = input.state();
        let op = match input.next() {
            Ok(cssparser::Token::Delim('+')) => 1,
            Ok(cssparser::Token::Delim('-')) => 2,
            _ => {
                input.reset(&before);
                break;
            }
        };
        input.skip_whitespace();
        let rhs = match parse_math_term(input, env, depth) {
            Ok(v) => v,
            Err(_) => {
                input.reset(&before);
                break;
            }
        };
        acc = if op == 1 {
            CalcExpr::Add(Box::new(acc), Box::new(rhs))
        } else {
            CalcExpr::Sub(Box::new(acc), Box::new(rhs))
        };
    }
    Ok(acc)
}

fn parse_math_term(
    input: &mut Parser,
    env: &ValueEnv,
    depth: u32,
) -> Result<CalcExpr, cssparser::ParseError<()>> {
    let mut acc = parse_math_atom(input, env, depth)?;
    loop {
        input.skip_whitespace();
        let before = input.state();
        let op = match input.next() {
            Ok(cssparser::Token::Delim('*')) => 1,
            Ok(cssparser::Token::Delim('/')) => 2,
            _ => {
                input.reset(&before);
                break;
            }
        };
        input.skip_whitespace();
        // The right side of * and / is a plain number.
        let n = match input.next() {
            Ok(cssparser::Token::Number { value, .. }) => *value as f32,
            _ => {
                input.reset(&before);
                break;
            }
        };
        acc = if op == 1 {
            CalcExpr::Mul(Box::new(acc), n)
        } else {
            CalcExpr::Div(Box::new(acc), n)
        };
    }
    Ok(acc)
}

fn parse_math_atom(
    input: &mut Parser,
    env: &ValueEnv,
    depth: u32,
) -> Result<CalcExpr, cssparser::ParseError<()>> {
    input.skip_whitespace();
    match input
        .next()
        .map_err(|_| cssparser::ParseError::custom(()))?
    {
        cssparser::Token::Number { value, .. } => Ok(CalcExpr::Px(*value as f32)),
        cssparser::Token::Percentage { unit_value, .. } => Ok(CalcExpr::Pct(*unit_value as f32)),
        cssparser::Token::Dimension { value, unit, .. } => {
            let v = *value as f32;
            let px = match unit.to_ascii_lowercase().as_str() {
                "px" => v,
                "pt" => v * 96.0 / 72.0,
                "em" => v * env.font_size,
                "rem" => v * env.root_font_size,
                "vw" => v * env.viewport_w / 100.0,
                "vh" => v * env.viewport_h / 100.0,
                "vmin" => v * env.viewport_w.min(env.viewport_h) / 100.0,
                "vmax" => v * env.viewport_w.max(env.viewport_h) / 100.0,
                "ex" | "ch" => v * env.font_size * 0.5,
                _ => v,
            };
            Ok(CalcExpr::Px(px))
        }
        cssparser::Token::ParenthesisBlock => {
            let inner = input.parse_nested_block(|i| parse_math_expr(i, env, depth + 1));
            inner.map_err(|_| cssparser::ParseError::custom(()))
        }
        cssparser::Token::Function(f) => {
            let name = f.to_ascii_lowercase();
            let e = input.parse_nested_block(|i| match name.as_str() {
                "calc" => parse_math_expr(i, env, depth + 1),
                _ => Err(cssparser::ParseError::custom(())),
            });
            e.map_err(|_| cssparser::ParseError::custom(()))
        }
        _ => Err(cssparser::ParseError::custom(())),
    }
}

// ---------------------------------------------------------------------------
// var() substitution
// ---------------------------------------------------------------------------

/// Substitute var(--x[, fallback]) references using the element's custom
/// properties. Detects cycles per spec (invalid at computed-value time).
pub fn substitute_vars(raw: &str, lookup: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    if !raw.contains("var(") {
        return Some(raw.to_string());
    }
    let mut out = String::with_capacity(raw.len());
    let mut parser = Parser::new(raw);
    let mut cycle = false;
    walk(&mut parser, &mut out, lookup, 0, &mut cycle);
    if cycle {
        None
    } else {
        Some(out)
    }
}

fn walk(
    parser: &mut Parser,
    out: &mut String,
    lookup: &dyn Fn(&str) -> Option<String>,
    depth: usize,
    cycle: &mut bool,
) {
    if *cycle || depth > 16 {
        *cycle = true;
        return;
    }
    loop {
        let before = parser.position();
        let tok = match parser.next_including_whitespace_and_comments() {
            Ok(t) => t,
            Err(_) => break,
        };
        let is_var =
            matches!(tok, cssparser::Token::Function(ref f) if f.eq_ignore_ascii_case("var"));
        let is_nested = matches!(
            tok,
            cssparser::Token::Function(_) | cssparser::Token::ParenthesisBlock
        );
        let text = parser.slice_from(before).to_string();
        if is_var {
            // Parse var() arguments from the block.
            let mut name = String::new();
            let mut fallback: Option<String> = None;
            let _ = parser.parse_nested_block(|inner| {
                inner.skip_whitespace();
                if let Ok(cssparser::Token::Ident(i)) = inner.next() {
                    name = i.to_string();
                }
                if inner.try_parse(|p| p.expect_comma()).is_ok() {
                    let start = inner.position();
                    while inner.next_including_whitespace_and_comments().is_ok() {}
                    let text = inner.slice_from(start).trim().to_string();
                    fallback = Some(text);
                }
                Ok::<(), cssparser::ParseError<()>>(())
            });
            match lookup(&name) {
                Some(v) => {
                    // The substituted value may itself contain var().
                    let mut sub = Parser::new(&v);
                    walk(&mut sub, out, lookup, depth + 1, cycle);
                }
                None => {
                    if let Some(fb) = fallback {
                        let mut sub = Parser::new(&fb);
                        walk(&mut sub, out, lookup, depth + 1, cycle);
                    } else {
                        *cycle = true; // invalid at computed-value time
                        return;
                    }
                }
            }
        } else if is_nested {
            // Recurse into nested functions/blocks (gradients, calc, rgb(…))
            // so var() references inside them are substituted too — copying
            // the block verbatim left `linear-gradient(135deg, var(--a),
            // var(--b))` unsubstituted and dropped the whole declaration.
            out.push_str(&text);
            let _ = parser.parse_nested_block(|inner| {
                walk(inner, out, lookup, depth + 1, cycle);
                Ok::<(), cssparser::ParseError<()>>(())
            });
            out.push(')');
        } else {
            out.push_str(&text);
        }
    }
}

// ---------------------------------------------------------------------------
// Token-level helpers
// ---------------------------------------------------------------------------

/// Split a raw declaration value on TOP-LEVEL whitespace only — whitespace
/// inside function/paren bodies and quoted strings does not split. The naive
/// `split_ascii_whitespace` cut `clamp(22px, 3.6vw, 54px)` into four garbage
/// tokens, which dropped whole shorthand declarations (`padding: 26px var(--pad)
/// 54px` with a clamped custom property lost its padding entirely, un-padded
/// every demo page) and broke background/shadow/flex component lists built
/// from math functions.
pub(crate) fn top_level_parts(raw: &str) -> Vec<&str> {
    let b = raw.as_bytes();
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut quote = 0u8;
    let mut start: Option<usize> = None;
    for (i, &c) in b.iter().enumerate() {
        if quote != 0 {
            if c == quote {
                quote = 0;
            }
            continue;
        }
        match c {
            b'\'' | b'"' => {
                quote = c;
                if start.is_none() {
                    start = Some(i);
                }
            }
            b'(' => {
                depth += 1;
                if start.is_none() {
                    start = Some(i);
                }
            }
            b')' => {
                depth = (depth - 1).max(0);
            }
            _ if depth == 0 && c.is_ascii_whitespace() => {
                if let Some(s) = start.take() {
                    parts.push(&raw[s..i]);
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(i);
                }
            }
        }
    }
    if let Some(s) = start {
        parts.push(&raw[s..]);
    }
    parts
}

fn next_tokens(input: &mut Parser) -> String {
    input.skip_whitespace();
    let start = input.position();
    while input.next_including_whitespace_and_comments().is_ok() {}
    input.slice_from(start).trim().to_string()
}

/// Parse one length/percentage with unit resolution (px, em, rem, %, pt, vw, vh,
/// vmin, vmax, unitless 0). Returns None for non-length values.
pub fn parse_lenpct(input: &mut Parser, env: &ValueEnv) -> Option<LenPct> {
    input.skip_whitespace();
    // calc()/min()/max()/clamp() are accepted wherever a length is.
    {
        let before = input.state();
        let is_math = matches!(
            input.next().ok()?,
            cssparser::Token::Function(ref f)
                if {
                    let f = f.to_ascii_lowercase();
                    f == "calc" || f == "min" || f == "max" || f == "clamp"
                }
        );
        input.reset(&before);
        if is_math {
            return parse_math_fn(input, env);
        }
    }
    match input.next().ok()? {
        cssparser::Token::Dimension { value, unit, .. } => {
            let v = *value as f32;
            Some(match unit.to_ascii_lowercase().as_str() {
                "px" => LenPct::Px(v),
                "pt" => LenPct::Px(v * 96.0 / 72.0),
                "em" => LenPct::Px(v * env.font_size),
                "rem" => LenPct::Px(v * env.root_font_size),
                "vw" => LenPct::Px(v * env.viewport_w / 100.0),
                "vh" => LenPct::Px(v * env.viewport_h / 100.0),
                "vmin" => LenPct::Px(v * env.viewport_w.min(env.viewport_h) / 100.0),
                "vmax" => LenPct::Px(v * env.viewport_w.max(env.viewport_h) / 100.0),
                "dvh" | "svh" | "lvh" => LenPct::Px(v * env.viewport_h / 100.0),
                "ex" | "ch" => LenPct::Px(v * env.font_size * 0.5),
                _ => LenPct::Px(v),
            })
        }
        cssparser::Token::Percentage { unit_value, .. } => Some(LenPct::Pct(*unit_value as f32)),
        cssparser::Token::Number { value, .. } if *value == 0.0 => Some(LenPct::Px(0.0)),
        _ => None,
    }
}

pub fn parse_lenpct_str(s: &str, env: &ValueEnv) -> Option<LenPct> {
    let mut parser = Parser::new(s);
    parse_lenpct(&mut parser, env)
}

pub fn parse_length_auto(s: &str, env: &ValueEnv) -> Option<Length> {
    let t = s.trim().to_ascii_lowercase();
    if t == "auto" {
        return Some(Length::Auto);
    }
    parse_lenpct_str(s, env).map(|l| match l {
        LenPct::Px(v) => Length::Px(v),
        LenPct::Pct(v) => Length::Pct(v),
    })
}

pub fn parse_number(s: &str) -> Option<f32> {
    let mut parser = Parser::new(s.trim());
    match parser.next().ok()? {
        cssparser::Token::Number { value, .. } => Some(*value as f32),
        cssparser::Token::Percentage { unit_value, .. } => Some(*unit_value as f32),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Colors
// ---------------------------------------------------------------------------

/// Parse any CSS color. `color::parse_color` covers hex, named, rgb(), hsl(),
/// lab/lch/oklab/oklch()/color() per CSS Color 4.
pub fn parse_color_str(s: &str, env: &ValueEnv) -> Option<Color> {
    let t = s.trim();
    if t.eq_ignore_ascii_case("currentcolor") {
        return env.current_color.or(Some(Color::BLACK));
    }
    if t.eq_ignore_ascii_case("transparent") {
        return Some(Color::from_rgba8(0, 0, 0, 0));
    }
    match peniko::color::parse_color(t) {
        Ok(dc) => {
            let solid: Color = dc.to_alpha_color::<Srgb>();
            Some(solid.clamp_alpha())
        }
        Err(_) => None,
    }
}

/// Parse exactly one color construct from a live parser (function with its
/// nested block, identifier, or hash — never more).
fn parse_color_tok(input: &mut Parser, env: &ValueEnv) -> Option<Color> {
    input.skip_whitespace();
    let start = input.position();
    match input.next() {
        Ok(cssparser::Token::Function(_)) => {
            // Consume the function's argument block (oklch(...), rgba(...), ...).
            let _ = input.parse_nested_block(|_inner| Ok::<(), cssparser::ParseError<()>>(()));
        }
        Ok(cssparser::Token::Ident(_)) | Ok(cssparser::Token::Hash(_)) => {}
        _ => return None,
    }
    let text = input.slice_from(start);
    parse_color_str(text, env)
}

// ---------------------------------------------------------------------------
// Gradients
// ---------------------------------------------------------------------------

#[allow(unused_assignments)] // saw_comma is a lookahead flag; final writes are dead by design
fn parse_gradient(input: &mut Parser, env: &ValueEnv) -> Option<GradientDesc> {
    input.skip_whitespace();
    let name = match input.next().ok()? {
        cssparser::Token::Function(ref f) => f.to_ascii_lowercase(),
        _ => return None,
    };
    let mut kind: Option<GradientKind> = None;
    let mut stops: Vec<(f32, Color)> = Vec::new();
    let _ = input.parse_nested_block(|inner| {
        // 1. Optional pre-stop geometry (angle / direction / shape).
        inner.skip_whitespace();
        if inner.is_exhausted() {
            return Ok::<(), cssparser::ParseError<()>>(());
        }
        let before = inner.position();
        let mut angle_deg: Option<f32> = None;
        let mut saw_comma = false;
        loop {
            inner.skip_whitespace();
            if inner.is_exhausted() {
                break;
            }
            let tok_before = inner.state();
            let tok = match inner.next_including_whitespace_and_comments() {
                Ok(t) => t,
                Err(_) => break,
            };
            match tok {
                cssparser::Token::Comma => {
                    saw_comma = true;
                    break;
                }
                cssparser::Token::Ident(ref id) if id.eq_ignore_ascii_case("to") => {
                    // Direction keywords: "to right", "to bottom left", etc.
                    let mut dir = String::new();
                    loop {
                        let p2 = inner.state();
                        match inner.next_including_whitespace_and_comments() {
                            Ok(cssparser::Token::Ident(ref id2)) => {
                                dir.push_str(&id2.to_ascii_lowercase());
                                dir.push(' ');
                            }
                            _ => {
                                inner.reset(&p2);
                                break;
                            }
                        }
                    }
                    angle_deg = Some(match dir.trim() {
                        "top" => 0.0,
                        "right" => 90.0,
                        "bottom" => 180.0,
                        "left" => 270.0,
                        "top right" => 45.0,
                        "right top" => 45.0,
                        "bottom right" => 135.0,
                        "right bottom" => 135.0,
                        "bottom left" => 225.0,
                        "left bottom" => 225.0,
                        "top left" => 315.0,
                        "left top" => 315.0,
                        _ => 180.0,
                    });
                }
                cssparser::Token::Dimension { value, unit, .. } => {
                    let u = unit.to_ascii_lowercase();
                    let deg = match u.as_str() {
                        "deg" => *value as f32,
                        "turn" => (*value as f32) * 360.0,
                        "rad" => (*value as f32) * 180.0 / std::f32::consts::PI,
                        "grad" => (*value as f32) * 0.9,
                        _ => 180.0,
                    };
                    angle_deg = Some(deg);
                }
                cssparser::Token::Ident(ref id)
                    if id.eq_ignore_ascii_case("circle")
                        || id.eq_ignore_ascii_case("ellipse")
                        || id.eq_ignore_ascii_case("from")
                        || id.eq_ignore_ascii_case("at") =>
                {
                    // shape/from/at keywords: skip tokens until comma (v0.1).
                    loop {
                        inner.skip_whitespace();
                        if inner.is_exhausted() {
                            break;
                        }
                        if inner.try_parse(|p| p.expect_comma()).is_ok() {
                            saw_comma = true;
                            break;
                        }
                        if inner.next_including_whitespace_and_comments().is_err() {
                            break;
                        }
                    }
                }
                _ => {
                    // Unknown token before the first comma: restore and treat
                    // as the start of the stops list.
                    inner.reset(&tok_before);
                    break;
                }
            }
            if angle_deg.is_some() && !saw_comma {
                inner.skip_whitespace();
                if inner.try_parse(|p| p.expect_comma()).is_ok() {
                    saw_comma = true;
                }
                break;
            }
            let _ = before;
        }
        kind = Some(match name.as_str() {
            "radial-gradient" | "-webkit-radial-gradient" => GradientKind::Radial {
                shape_pct: (0.5, 0.5),
            },
            "conic-gradient" => GradientKind::Conic {
                angle: angle_deg.unwrap_or(0.0) * (std::f32::consts::PI / 180.0),
            },
            _ => GradientKind::Linear {
                angle: angle_deg.unwrap_or(180.0) * (std::f32::consts::PI / 180.0),
            },
        });

        // 2. Color stops.
        loop {
            inner.skip_whitespace();
            if inner.is_exhausted() {
                break;
            }
            let color = parse_color_tok(inner, env);
            if let Some(c) = color {
                // Stop position: a percentage OR an angle (deg/grad/rad/turn —
                // conic gradients position stops in degrees). CSS double-
                // position stops (`teal 0deg 128deg`) push the same color
                // twice; parsing only percentages left every conic stop
                // unpositioned (the dashboard donut rendered solid teal).
                let read_offset = |inner: &mut Parser| -> Option<f32> {
                    let p3 = inner.state();
                    inner.skip_whitespace();
                    if let Ok(tok) = inner.next_including_whitespace_and_comments() {
                        match tok {
                            cssparser::Token::Percentage { unit_value, .. } => {
                                return Some(*unit_value as f32 / 100.0);
                            }
                            cssparser::Token::Dimension { unit, value, .. } => {
                                let v = *value as f32;
                                let frac = match unit.to_ascii_lowercase().as_str() {
                                    "deg" => v / 360.0,
                                    "grad" => v / 400.0,
                                    "turn" => v,
                                    "rad" => v / (2.0 * std::f32::consts::PI),
                                    _ => {
                                        inner.reset(&p3);
                                        return None;
                                    }
                                };
                                return Some(frac);
                            }
                            _ => {}
                        }
                    }
                    inner.reset(&p3);
                    None
                };
                match (read_offset(inner), read_offset(inner)) {
                    (Some(a), Some(b)) => {
                        stops.push((a, c));
                        stops.push((b, c));
                    }
                    (Some(a), None) => stops.push((a, c)),
                    // A position without a color is garbage: treat as unpositioned.
                    (None, Some(_)) | (None, None) => stops.push((-1.0, c)),
                }
            } else {
                while inner.next_including_whitespace_and_comments().is_ok() {}
            }
            inner.skip_whitespace();
            if inner.try_parse(|p| p.expect_comma()).is_err() {
                break;
            }
        }
        Ok::<(), cssparser::ParseError<()>>(())
    });
    let kind = kind.unwrap_or(GradientKind::Linear {
        angle: std::f32::consts::PI,
    });
    // Distribute unspecified offsets per CSS spec.
    let n = stops.len();
    if n == 0 {
        return None;
    }
    if n >= 2 {
        if stops[0].0 < 0.0 {
            stops[0].0 = 0.0;
        }
        if stops[n - 1].0 < 0.0 {
            stops[n - 1].0 = 1.0;
        }
        let mut i = 0;
        while i < n {
            if stops[i].0 < 0.0 {
                let start = i - 1;
                let mut end = i;
                while end < n && stops[end].0 < 0.0 {
                    end += 1;
                }
                let lo = stops[start.min(n - 1)].0;
                let hi = if end < n { stops[end].0 } else { 1.0 };
                let count = (end - start) as f32;
                for k in start + 1..end {
                    stops[k].0 = lo + (hi - lo) * (k - start) as f32 / count;
                }
                i = end;
            } else {
                i += 1;
            }
        }
    } else if n == 1 {
        stops[0].0 = 0.0;
    }
    Some(GradientDesc {
        kind,
        stops,
        interp: ColorSpaceTag::Oklab,
    })
}

// ---------------------------------------------------------------------------
// Parsed values
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum ParsedValue {
    Length(Length),
    LenPct(LenPct),
    Num(f32),
    Color(Color),
    Keyword(String),
    Sides([Length; 4]),
    RadiusSides([LenPct; 4]),
    BgLayers(Vec<BackgroundLayer>),
    BgSizes(Vec<BgSize>),
    BgPositions(Vec<[LenPct; 2]>),
    BgRepeats(Vec<BgRepeat>),
    Colors(Vec<Color>),
    BorderWidths([f32; 4]),
    BorderStyles([BorderStyleKind; 4]),
    Border(Box<BorderSpec>),
    Shadows(Vec<Shadow>),
    Transform(TransformList),
    Filters(Vec<FilterFn>),
    ClipPath(ClipPath),
    Transition(Vec<TransitionSpec>),
    TransitionProps(Vec<String>),
    Times(Vec<f32>),
    Easings(Vec<Easing>),
    TextDecor(Box<TextDecorSpec>),
    VAlign(VAlign),
    Animations(Vec<AnimationSpec>),
    Fonts(Vec<String>),
    GridTemplate(GridTemplate),
    GridLine(GridPlacement),
    LineHeight(LineHeight),
    AspectRatio(f32),
    ZIndex(i32),
    Order(i32),
    Flex(f32, f32, Length),
    Content(Box<str>),
    AutoKw,
    NoneKw,
}

/// `border[-top|-right|-bottom|-left]: <width> <style> <color>` (any subset).
#[derive(Debug, Clone, PartialEq)]
pub struct BorderSpec {
    pub width: f32,
    pub style: BorderStyleKind,
    pub color: Option<Color>,
}

/// Parsed `text-decoration` shorthand.
#[derive(Debug, Clone, PartialEq)]
pub struct TextDecorSpec {
    pub underline: bool,
    pub overline: bool,
    pub line_through: bool,
    pub color: Option<Color>,
    pub thickness: Option<f32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TransitionSpec {
    pub property: String, // "all" or property name
    pub duration: f32,
    pub easing: Easing,
    pub delay: f32,
}

pub const ANIM_INFINITE: f32 = -1.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AnimDirection {
    Normal,
    Reverse,
    Alternate,
    AlternateReverse,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AnimFill {
    None,
    Forwards,
    Backwards,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AnimPlayState {
    Running,
    Paused,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AnimationSpec {
    pub name: String,
    pub duration: f32,
    pub easing: Easing,
    pub delay: f32,
    pub iteration: f32, // ANIM_INFINITE = infinite
    pub direction: AnimDirection,
    pub fill: AnimFill,
    pub play_state: AnimPlayState,
}

impl Default for AnimationSpec {
    fn default() -> Self {
        AnimationSpec {
            name: String::new(),
            duration: 0.0,
            easing: Easing::Ease,
            delay: 0.0,
            iteration: 1.0,
            direction: AnimDirection::Normal,
            fill: AnimFill::None,
            play_state: AnimPlayState::Running,
        }
    }
}

// Grid types (mirrored to taffy at layout time).
#[derive(Debug, Clone, PartialEq)]
pub enum Track {
    Px(f32),
    Pct(f32),
    Fr(f32),
    Auto,
    MinContent,
    MaxContent,
    Minmax(Box<Track>, Box<Track>),
    Repeat {
        count: RepeatCount,
        tracks: Vec<Track>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RepeatCount {
    N(u32),
    AutoFill,
    AutoFit,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct GridTemplate {
    pub tracks: Vec<Track>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GridLine {
    Auto,
    Line(i32),
    Span(u32),
}

/// `grid-column` / `grid-row`: start and end placement lines.
#[derive(Debug, Clone, PartialEq)]
pub struct GridPlacement {
    pub start: GridLine,
    pub end: GridLine,
}

impl Default for GridPlacement {
    fn default() -> Self {
        GridPlacement {
            start: GridLine::Auto,
            end: GridLine::Auto,
        }
    }
}

/// Parse a raw declaration value into a typed value for `prop`.
/// Returns None if unparseable (declaration dropped).
pub fn parse_declaration(prop: &PropertyId, raw: &str, env: &ValueEnv) -> Option<ParsedValue> {
    let t = raw.trim();
    let lower = t.to_ascii_lowercase();
    if lower == "inherit" || lower == "initial" || lower == "unset" || lower == "revert" {
        return Some(ParsedValue::Keyword(lower));
    }
    let mut parser = Parser::new(t);
    parse_declaration_inner(prop, t, &mut parser, env)
}

fn parse_declaration_inner(
    prop: &PropertyId,
    raw: &str,
    _parser: &mut Parser,
    env: &ValueEnv,
) -> Option<ParsedValue> {
    use PropertyId::*;
    // Properties parsed purely by keyword:
    if let Some(v) = try_keyword_prop(prop, raw) {
        return Some(ParsedValue::Keyword(v));
    }
    match prop {
        // lengths
        Width | Height | MinWidth | MinHeight | MaxWidth | MaxHeight | Top | Right | Bottom
        | Left | MarginTop | MarginRight | MarginBottom | MarginLeft | PaddingTop
        | PaddingRight | PaddingBottom | PaddingLeft | FlexBasis | FontSize | OutlineOffset => {
            if raw.trim().eq_ignore_ascii_case("auto") {
                return Some(ParsedValue::AutoKw);
            }
            if prop == &FontSize && raw.trim().ends_with('%') {
                let p = parse_number(raw.trim().trim_end_matches('%'))?;
                return Some(ParsedValue::LenPct(LenPct::Pct(p / 100.0)));
            }
            parse_length_auto(raw, env).map(ParsedValue::Length)
        }
        Margin | Padding | Inset => parse_sides(raw, env).map(ParsedValue::Sides),
        Gap | RowGap | ColumnGap => {
            // gap: 10px | 10px 20px (row column)
            let mut parts = top_level_parts(raw).into_iter();
            let first = parts.next()?;
            let second = parts.next().unwrap_or(first);
            let a = parse_lenpct_str(first, env).unwrap_or(LenPct::Px(0.0));
            let b = if parts.next().is_some() {
                // grid gap only; keep first pair
                a
            } else {
                parse_lenpct_str(second, env).unwrap_or(a)
            };
            // Store row gap in Sides[0], column in Sides[1]
            let to_len = |l: LenPct| match l {
                LenPct::Px(v) => Length::Px(v),
                LenPct::Pct(v) => Length::Pct(v),
            };
            Some(ParsedValue::Sides([
                to_len(a),
                to_len(b),
                Length::zero(),
                Length::zero(),
            ]))
        }
        BorderRadius => parse_radius(raw, env).map(ParsedValue::RadiusSides),
        ZIndex => {
            if raw.trim() == "auto" {
                Some(ParsedValue::ZIndex(0))
            } else {
                parse_number(raw.trim()).map(|v| ParsedValue::ZIndex(v as i32))
            }
        }
        Order => parse_number(raw.trim()).map(|v| ParsedValue::Order(v as i32)),
        AspectRatio => {
            if let Some((a, b)) = raw.split_once('/') {
                let a = parse_number(a.trim())?;
                let b = parse_number(b.trim())?;
                Some(ParsedValue::AspectRatio(a / b))
            } else {
                parse_number(raw.trim()).map(ParsedValue::AspectRatio)
            }
        }
        Opacity | FlexGrow | FlexShrink | Perspective => {
            parse_number(raw.trim()).map(ParsedValue::Num)
        }
        // keyword-valued extras
        BackgroundClip | WebkitBackgroundClip => {
            Some(ParsedValue::Keyword(raw.trim().to_ascii_lowercase()))
        }
        // colors
        Color | BackgroundColor | OutlineColor | CaretColor | AccentColor | TextDecorationColor
        | ScrollbarColor => parse_color_str(raw, env).map(ParsedValue::Color),
        BorderColor => {
            let colors = parse_color_list(raw, env);
            if colors.is_empty() {
                None
            } else {
                Some(ParsedValue::Colors(colors))
            }
        }
        // borders
        BorderWidth => parse_border_widths(raw, env).map(ParsedValue::BorderWidths),
        BorderStyle => parse_border_styles(raw).map(ParsedValue::BorderStyles),
        Border | BorderTop | BorderRight | BorderBottom | BorderLeft => {
            parse_border_shorthand(raw, env).map(|b| ParsedValue::Border(Box::new(b)))
        }
        Outline => parse_border_shorthand(raw, env).map(|b| ParsedValue::Border(Box::new(b))),
        // backgrounds
        Background => parse_background_shorthand(raw, env),
        BackgroundImage => {
            let mut layers = Vec::new();
            for part in split_commas(raw) {
                let mut pp = Parser::new(&part);
                if let Some(g) = parse_gradient(&mut pp, env) {
                    layers.push(BackgroundLayer {
                        color: None,
                        image: Some(crate::values::BackgroundImage::Gradient(g)),
                        ..BackgroundLayer::color_only(None)
                    });
                } else if let Some(u) = extract_url(&part) {
                    if !u.is_empty() {
                        layers.push(BackgroundLayer {
                            color: None,
                            image: Some(crate::values::BackgroundImage::Url(u)),
                            ..BackgroundLayer::color_only(None)
                        });
                    }
                } else if part.trim().eq_ignore_ascii_case("none") {
                    // empty layer
                }
            }
            Some(ParsedValue::BgLayers(layers))
        }
        BackgroundSize => parse_bg_sizes(raw, env).map(ParsedValue::BgSizes),
        BackgroundPosition => parse_bg_positions(raw, env).map(ParsedValue::BgPositions),
        BackgroundRepeat => parse_bg_repeats(raw).map(ParsedValue::BgRepeats),
        // shadows
        BoxShadow | TextShadow => parse_shadow_list(raw, env).map(ParsedValue::Shadows),
        // transforms
        Transform | Translate | Rotate | Scale => {
            parse_transform_prop(prop, raw, env).map(ParsedValue::Transform)
        }
        Filter | BackdropFilter => parse_filter_list(raw, env).map(ParsedValue::Filters),
        ClipPath => parse_clip_path(raw, env).map(ParsedValue::ClipPath),
        // typography
        FontFamily => Some(ParsedValue::Fonts(parse_font_families(raw))),
        LineHeight => {
            let t = raw.trim().to_ascii_lowercase();
            if t == "normal" {
                Some(ParsedValue::LineHeight(crate::values::LineHeight::Normal))
            } else if let Ok(n) = t.parse::<f32>() {
                Some(ParsedValue::LineHeight(crate::values::LineHeight::Factor(
                    n,
                )))
            } else {
                parse_lenpct_str(&t, env)
                    .map(|l| crate::values::LineHeight::Px(l.resolve(env.font_size)))
                    .map(ParsedValue::LineHeight)
            }
        }
        LetterSpacing | WordSpacing => {
            if raw.trim().eq_ignore_ascii_case("normal") {
                Some(ParsedValue::Num(0.0))
            } else {
                parse_lenpct_str(raw, env)
                    .map(|l| l.resolve(env.font_size))
                    .map(ParsedValue::Num)
            }
        }
        FontWeight => {
            let t = raw.trim();
            let w = match t.to_ascii_lowercase().as_str() {
                "normal" => 400.0,
                "bold" => 700.0,
                "bolder" => 800.0,
                "lighter" => 300.0,
                _ => parse_number(t).unwrap_or(400.0),
            };
            Some(ParsedValue::Num(w.clamp(1.0, 1000.0)))
        }
        VerticalAlign => parse_vertical_align(raw, env).map(ParsedValue::VAlign),
        TextDecoration => parse_text_decor(raw, env).map(|t| ParsedValue::TextDecor(Box::new(t))),
        TextDecorationLine => {
            let k = raw.trim().to_ascii_lowercase();
            Some(ParsedValue::TextDecor(Box::new(TextDecorSpec {
                underline: k.contains("underline"),
                overline: k.contains("overline"),
                line_through: k.contains("line-through"),
                color: None,
                thickness: None,
            })))
        }
        TextDecorationThickness => parse_lenpct_str(raw, env)
            .map(|l| l.resolve(env.font_size))
            .map(ParsedValue::Num),
        LineClamp | WebkitLineClamp => {
            parse_number(raw.trim()).map(|v| ParsedValue::Order(v as i32))
        }
        Flex => parse_flex_shorthand(raw, env),
        Transition => parse_transition_shorthand(raw),
        TransitionProperty => {
            let props: Vec<String> = split_commas(raw)
                .into_iter()
                .map(|p| p.trim().to_ascii_lowercase())
                .collect();
            Some(ParsedValue::TransitionProps(props))
        }
        TransitionDuration | TransitionDelay => {
            let vals: Vec<f32> = split_commas(raw).iter().map(|p| parse_time(p)).collect();
            Some(ParsedValue::Times(vals))
        }
        TransitionTimingFunction => {
            let easings: Vec<Easing> = split_commas(raw).iter().map(|p| parse_easing(p)).collect();
            Some(ParsedValue::Easings(easings))
        }
        Animation
        | AnimationName
        | AnimationDuration
        | AnimationTimingFunction
        | AnimationDelay
        | AnimationIterationCount
        | AnimationDirection
        | AnimationFillMode
        | AnimationPlayState => parse_animation_prop(prop, raw),
        // grid
        GridTemplateColumns | GridTemplateRows => {
            parse_grid_template(raw, env).map(ParsedValue::GridTemplate)
        }
        GridAutoColumns | GridAutoRows => {
            parse_grid_template(raw, env).map(ParsedValue::GridTemplate)
        }
        GridColumn | GridRow => parse_grid_line(raw).map(ParsedValue::GridLine),
        ListStyleType => {
            let k = raw.trim().to_ascii_lowercase();
            if matches!(
                k.as_str(),
                "disc"
                    | "circle"
                    | "square"
                    | "decimal"
                    | "none"
                    | "decimal-leading-zero"
                    | "lower-alpha"
                    | "upper-alpha"
                    | "lower-roman"
                    | "upper-roman"
                    | "georgian"
                    | "armenian"
                    | "latin"
                    | "disclosure-open"
                    | "disclosure-closed"
                    | ""
            ) {
                Some(ParsedValue::Keyword(k))
            } else {
                Some(ParsedValue::Keyword(k))
            }
        }
        Content => {
            if raw.trim().eq_ignore_ascii_case("none") || raw.trim().eq_ignore_ascii_case("normal")
            {
                Some(ParsedValue::NoneKw)
            } else if raw.trim().starts_with("attr(") {
                Some(ParsedValue::NoneKw) // attr() content is not supported
            } else {
                let s = raw.trim().trim_matches('"').trim_matches('\'');
                Some(ParsedValue::Content(s.into()))
            }
        }
        _ => {
            // Fallback: keep as keyword-ish text (enumerated values).
            Some(ParsedValue::Keyword(raw.trim().to_ascii_lowercase()))
        }
    }
}

fn try_keyword_prop(prop: &PropertyId, raw: &str) -> Option<String> {
    use PropertyId::*;
    // Enumerated properties with only keyword values.
    const KEYWORD_PROPS: &[&PropertyId] = &[
        &Display,
        &Position,
        &BoxSizing,
        &Overflow,
        &OverflowX,
        &OverflowY,
        &TextAlign,
        &TextTransform,
        &WhiteSpace,
        &OverflowWrap,
        &WordBreak,
        &TextOverflow,
        &ObjectFit,
        &Visibility,
        &PointerEvents,
        &UserSelect,
        &Cursor,
        &FlexDirection,
        &FlexWrap,
        &JustifyContent,
        &AlignItems,
        &AlignSelf,
        &AlignContent,
        &GridAutoFlow,
        &TransformOrigin,
        &FontStyle,
        &FontVariantNumeric,
        &Direction,
        &ScrollbarWidth,
        &ScrollBehavior,
        &MixBlendMode,
        &BackfaceVisibility,
        &Appearance,
        &TouchAction,
        &FontStretch,
        &Isolation,
        &AnimationDirection,
        &AnimationFillMode,
        &AnimationPlayState,
        &TransitionBehavior,
        &TextDecorationSkipInk,
    ];
    if KEYWORD_PROPS.contains(&prop) {
        Some(raw.trim().to_ascii_lowercase())
    } else {
        None
    }
}

fn parse_sides(raw: &str, env: &ValueEnv) -> Option<[Length; 4]> {
    let parts: Vec<&str> = top_level_parts(raw);
    let to_len = |s: &str| -> Option<Length> { parse_length_auto(s, env) };
    let vals: Vec<Length> = match parts.len() {
        1 => vec![
            to_len(parts[0])?,
            to_len(parts[0])?,
            to_len(parts[0])?,
            to_len(parts[0])?,
        ],
        2 => vec![
            to_len(parts[0])?,
            to_len(parts[1])?,
            to_len(parts[0])?,
            to_len(parts[1])?,
        ],
        3 => vec![
            to_len(parts[0])?,
            to_len(parts[1])?,
            to_len(parts[2])?,
            to_len(parts[1])?,
        ],
        4 => vec![
            to_len(parts[0])?,
            to_len(parts[1])?,
            to_len(parts[2])?,
            to_len(parts[3])?,
        ],
        _ => return None,
    };
    // CSS order: top right bottom left
    Some([vals[0], vals[1], vals[2], vals[3]])
}

fn parse_radius(raw: &str, env: &ValueEnv) -> Option<[LenPct; 4]> {
    // Top-level slash: the vertical-radii separator, not a slash inside a
    // function (`clamp(...)` corner sizes).
    let (h, _v) = match find_top_level_slash(raw) {
        Some(i) => (&raw[..i], Some(&raw[i + 1..])),
        None => (raw, None),
    };
    let _ = _v;
    let parts: Vec<&str> = top_level_parts(h);
    let p = |s: &str| parse_lenpct_str(s, env).unwrap_or(LenPct::Px(0.0));
    Some(match parts.len() {
        1 => [p(parts[0]); 4],
        2 => [p(parts[0]), p(parts[1]), p(parts[0]), p(parts[1])],
        3 => [p(parts[0]), p(parts[1]), p(parts[2]), p(parts[1])],
        4 => [p(parts[0]), p(parts[1]), p(parts[2]), p(parts[3])],
        _ => [LenPct::Px(0.0); 4],
    })
}

fn parse_color_list(raw: &str, env: &ValueEnv) -> Vec<Color> {
    split_commas_keep_parens(raw)
        .iter()
        .filter_map(|s| parse_color_str(s, env))
        .collect()
}

/// Split on top-level commas (respecting parens for color functions etc.).
pub fn split_commas_keep_parens(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut cur = String::new();
    for c in s.chars() {
        match c {
            '(' => {
                depth += 1;
                cur.push(c);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                cur.push(c);
            }
            ',' if depth == 0 => {
                out.push(cur.trim().to_string());
                cur = String::new();
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

fn split_commas(s: &str) -> Vec<String> {
    split_commas_keep_parens(s)
}

pub fn extract_url(v: &str) -> Option<String> {
    let i = v.find("url(")?;
    let rest = v[i + 4..].trim_start();
    let end = rest.find(')')?;
    let u = rest[..end].trim().trim_matches('"').trim_matches('\'');
    Some(u.to_string())
}

/// Index of the first `/` at TOP LEVEL (outside parens/quotes) — the
/// position/size separator of a background layer. Naive `find('/')` also hit
/// the slash inside `oklch(1 0 0 / 72%)`, splitting the color in half and
/// silently dropping the background of every glass panel.
fn find_top_level_slash(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut depth = 0i32;
    let mut quote = 0u8;
    for (i, &c) in b.iter().enumerate() {
        if quote != 0 {
            if c == quote {
                quote = 0;
            }
            continue;
        }
        match c {
            b'\'' | b'"' => quote = c,
            b'(' => depth += 1,
            b')' => depth = (depth - 1).max(0),
            b'/' if depth == 0 => return Some(i),
            _ => {}
        }
    }
    None
}

fn parse_background_shorthand(raw: &str, env: &ValueEnv) -> Option<ParsedValue> {
    let mut color = None;
    let mut layers: Vec<BackgroundLayer> = Vec::new();
    for part in split_commas(raw) {
        let mut size = BgSize::Auto;
        let mut position = [LenPct::Pct(0.0), LenPct::Pct(0.0)];
        let mut repeat = BgRepeat::Repeat;
        let mut have_pos = false;
        // `pos / size` split (the slash belongs to the position/size group,
        // and must be top-level — see find_top_level_slash).
        let (before, after) = match find_top_level_slash(&part) {
            Some(i) => (&part[..i], Some(&part[i + 1..])),
            None => (part.as_str(), None),
        };
        if let Some(sz) = after {
            if let Some(s) = parse_bg_size(sz, env) {
                size = s;
            }
        }
        let mut words: Vec<&str> = top_level_parts(before);
        // Pull out repeat keywords first.
        words.retain(|w| match w.to_ascii_lowercase().as_str() {
            "repeat" => {
                repeat = BgRepeat::Repeat;
                false
            }
            "no-repeat" => {
                repeat = BgRepeat::NoRepeat;
                false
            }
            "repeat-x" => {
                repeat = BgRepeat::RepeatX;
                false
            }
            "repeat-y" => {
                repeat = BgRepeat::RepeatY;
                false
            }
            "space" | "round" => false,
            _ => true,
        });
        // Try the image / color on the remaining text.
        let rest = words.join(" ");
        let mut image = None;
        if !rest.is_empty() {
            let mut pp = Parser::new(&rest);
            if let Some(g) = parse_gradient(&mut pp, env) {
                image = Some(BackgroundImage::Gradient(g));
            } else if let Some(u) = extract_url(&rest) {
                if !u.is_empty() {
                    image = Some(BackgroundImage::Url(u));
                }
            }
        }
        // A whole-segment color comes FIRST: `oklch(0.98 0 0)` contains bare
        // `0` components that would otherwise be mistaken for position
        // lengths, dropping the color and leaving an empty (invisible) layer.
        if image.is_none() {
            if let Some(c) = parse_color_str(&rest, env) {
                color = Some(c);
                continue;
            }
        }
        // Position keywords/lengths from the remaining words.
        let mut pos_words: Vec<&str> = Vec::new();
        if image.is_none() {
            // All remaining words are either a color or position parts.
            for w in &words {
                let lw = w.to_ascii_lowercase();
                if matches!(lw.as_str(), "left" | "right" | "top" | "bottom" | "center") {
                    pos_words.push(w);
                } else if parse_lenpct_str(w, env).is_some() {
                    pos_words.push(w);
                }
            }
            if pos_words.len() != words.len() {
                // Non-position words remain: treat joined leftovers as color.
                let leftover: Vec<&str> = words
                    .iter()
                    .filter(|w| !pos_words.contains(w))
                    .copied()
                    .collect();
                let lt = leftover.join(" ");
                if !lt.is_empty() {
                    if let Some(c) = parse_color_str(&lt, env) {
                        color = Some(c);
                    }
                }
            }
        }
        if !pos_words.is_empty() {
            if let Some(p) = parse_bg_position(&pos_words.join(" "), env) {
                position = p;
                have_pos = true;
            }
        }
        let _ = have_pos;
        if color.is_none() {
            if let Some(c) = parse_color_str(&rest, env) {
                if image.is_none() && pos_words.is_empty() {
                    color = Some(c);
                }
            }
        }
        if image.is_none() && !layers.is_empty() {
            continue; // color-only extra segment
        }
        layers.push(BackgroundLayer {
            color: None,
            image,
            size,
            position,
            repeat,
        });
    }
    if color.is_none() && layers.is_empty() {
        return None;
    }
    layers.push(BackgroundLayer::color_only(color));
    Some(ParsedValue::BgLayers(layers))
}

fn parse_bg_sizes(raw: &str, env: &ValueEnv) -> Option<Vec<BgSize>> {
    let out: Vec<BgSize> = split_commas(raw)
        .iter()
        .filter_map(|p| parse_bg_size(p, env))
        .collect();
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn parse_bg_size(s: &str, env: &ValueEnv) -> Option<BgSize> {
    let t = s.trim().to_ascii_lowercase();
    if t == "cover" {
        return Some(BgSize::Cover);
    }
    if t == "contain" {
        return Some(BgSize::Contain);
    }
    let parts: Vec<&str> = top_level_parts(&t);
    let dim = |w: &str| -> Option<BgDim> {
        if w == "auto" {
            Some(BgDim::Auto)
        } else {
            parse_lenpct_str(w, env).map(BgDim::LenPct)
        }
    };
    match parts.len() {
        1 => dim(parts[0]).map(|d| BgSize::Explicit(d, BgDim::Auto)),
        2 => {
            let a = dim(parts[0]);
            let b = dim(parts[1]);
            match (a, b) {
                (Some(a), Some(b)) => Some(BgSize::Explicit(a, b)),
                _ => None,
            }
        }
        _ => None,
    }
}

fn parse_bg_positions(raw: &str, env: &ValueEnv) -> Option<Vec<[LenPct; 2]>> {
    let out: Vec<[LenPct; 2]> = split_commas(raw)
        .iter()
        .filter_map(|p| parse_bg_position(p, env))
        .collect();
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn parse_bg_position(s: &str, env: &ValueEnv) -> Option<[LenPct; 2]> {
    let t = s.trim().to_ascii_lowercase();
    let kw = |w: &str| -> Option<LenPct> {
        Some(match w {
            "left" | "top" => LenPct::Pct(0.0),
            "center" => LenPct::Pct(0.5),
            "right" | "bottom" => LenPct::Pct(1.0),
            _ => return None,
        })
    };
    let mut parts = top_level_parts(&t).into_iter();
    let x = parts.next()?;
    let y = parts.next().unwrap_or("center");
    // Keyword forms may be swapped ("top center"); normalize by known sets.
    let xk = kw(x).or_else(|| parse_lenpct_str(x, env));
    let yk = kw(y).or_else(|| parse_lenpct_str(y, env));
    match (xk, yk) {
        (Some(a), Some(b)) => {
            // If the first token is a vertical keyword and second horizontal,
            // accept the swapped order (approximation: keep as written).
            Some([a, b])
        }
        _ => None,
    }
}

fn parse_bg_repeats(raw: &str) -> Option<Vec<BgRepeat>> {
    let out: Vec<BgRepeat> = split_commas(raw)
        .iter()
        .filter_map(|p| match p.trim().to_ascii_lowercase().as_str() {
            "repeat-x" => Some(BgRepeat::RepeatX),
            "repeat-y" => Some(BgRepeat::RepeatY),
            "no-repeat" => Some(BgRepeat::NoRepeat),
            "repeat" => Some(BgRepeat::Repeat),
            "space" | "round" => Some(BgRepeat::Repeat),
            _ => None,
        })
        .collect();
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Split on whitespace but keep parenthesized groups (color functions) whole.
fn split_ws_paren_aware(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    for c in s.chars() {
        match c {
            '(' => {
                depth += 1;
                cur.push(c);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                cur.push(c);
            }
            c if c.is_whitespace() && depth == 0 => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Parse `border[-top|-right|-bottom|-left]` / `outline`: width? style? color?
fn parse_border_shorthand(raw: &str, env: &ValueEnv) -> Option<BorderSpec> {
    let mut spec = BorderSpec {
        width: 0.0,
        style: BorderStyleKind::None,
        color: None,
    };
    let mut have_width = false;
    for w in split_ws_paren_aware(raw) {
        let lw = w.to_ascii_lowercase();
        if let Some(k) = match lw.as_str() {
            "none" => Some(BorderStyleKind::None),
            "hidden" => Some(BorderStyleKind::Hidden),
            "solid" => Some(BorderStyleKind::Solid),
            "double" => Some(BorderStyleKind::Double),
            "dotted" => Some(BorderStyleKind::Dotted),
            "dashed" => Some(BorderStyleKind::Dashed),
            "groove" => Some(BorderStyleKind::Groove),
            "ridge" => Some(BorderStyleKind::Ridge),
            "inset" => Some(BorderStyleKind::Inset),
            "outset" => Some(BorderStyleKind::Outset),
            _ => None,
        } {
            spec.style = k;
            continue;
        }
        if let Some(c) = parse_color_str(&w, env) {
            spec.color = Some(c);
            continue;
        }
        if let Some(width) = border_width_token(&lw, env) {
            spec.width = width;
            have_width = true;
        }
    }
    if spec.style.paints() {
        if !have_width {
            spec.width = 3.0; // CSS `medium`
        }
        if spec.style == BorderStyleKind::None || spec.style == BorderStyleKind::Hidden {
            spec.width = 0.0;
        }
        if spec.color.is_none() {
            spec.color = env.current_color;
        }
    } else {
        spec.width = 0.0;
    }
    Some(spec)
}

fn border_width_token(w: &str, env: &ValueEnv) -> Option<f32> {
    match w {
        "thin" => Some(1.0),
        "medium" => Some(3.0),
        "thick" => Some(5.0),
        _ => parse_lenpct_str(w, env).map(|l| l.resolve(0.0)),
    }
}

fn parse_border_widths(raw: &str, env: &ValueEnv) -> Option<[f32; 4]> {
    let one = |w: &str| -> f32 { border_width_token(&w.to_ascii_lowercase(), env).unwrap_or(3.0) };
    let parts: Vec<&str> = top_level_parts(raw);
    Some(match parts.len() {
        1 => [one(parts[0]); 4],
        2 => [one(parts[0]), one(parts[1]), one(parts[0]), one(parts[1])],
        3 => [one(parts[0]), one(parts[1]), one(parts[2]), one(parts[1])],
        4 => [one(parts[0]), one(parts[1]), one(parts[2]), one(parts[3])],
        _ => return None,
    })
}

fn parse_border_styles(raw: &str) -> Option<[BorderStyleKind; 4]> {
    let one = |w: &str| match w.to_ascii_lowercase().as_str() {
        "none" => BorderStyleKind::None,
        "hidden" => BorderStyleKind::Hidden,
        "double" => BorderStyleKind::Double,
        "dotted" => BorderStyleKind::Dotted,
        "dashed" => BorderStyleKind::Dashed,
        "groove" => BorderStyleKind::Groove,
        "ridge" => BorderStyleKind::Ridge,
        "inset" => BorderStyleKind::Inset,
        "outset" => BorderStyleKind::Outset,
        _ => BorderStyleKind::Solid,
    };
    let parts: Vec<&str> = top_level_parts(raw);
    Some(match parts.len() {
        1 => [one(parts[0]); 4],
        2 => [one(parts[0]), one(parts[1]), one(parts[0]), one(parts[1])],
        3 => [one(parts[0]), one(parts[1]), one(parts[2]), one(parts[1])],
        4 => [one(parts[0]), one(parts[1]), one(parts[2]), one(parts[3])],
        _ => return None,
    })
}

fn parse_text_decor(raw: &str, env: &ValueEnv) -> Option<TextDecorSpec> {
    let mut spec = TextDecorSpec {
        underline: false,
        overline: false,
        line_through: false,
        color: None,
        thickness: None,
    };
    let mut none = false;
    for w in top_level_parts(raw) {
        let lw = w.to_ascii_lowercase();
        match lw.as_str() {
            "underline" => spec.underline = true,
            "overline" => spec.overline = true,
            "line-through" => spec.line_through = true,
            "none" => none = true,
            "auto" | "from-font" | "solid" | "double" | "dotted" | "dashed" | "wavy" => {}
            _ => {
                if spec.color.is_none() {
                    if let Some(c) = parse_color_str(w, env) {
                        spec.color = Some(c);
                        continue;
                    }
                }
                if spec.thickness.is_none() {
                    if let Some(l) = parse_lenpct_str(w, env) {
                        spec.thickness = Some(l.resolve(env.font_size));
                    }
                }
            }
        }
    }
    if none {
        spec.underline = false;
        spec.overline = false;
        spec.line_through = false;
    }
    Some(spec)
}

fn parse_vertical_align(raw: &str, env: &ValueEnv) -> Option<VAlign> {
    let t = raw.trim().to_ascii_lowercase();
    Some(match t.as_str() {
        "baseline" => VAlign::Baseline,
        "sub" => VAlign::Sub,
        "super" => VAlign::Super,
        "top" => VAlign::Top,
        "bottom" => VAlign::Bottom,
        "middle" => VAlign::Middle,
        "text-top" => VAlign::TextTop,
        "text-bottom" => VAlign::TextBottom,
        _ => {
            let l = parse_lenpct_str(&t, env)?;
            VAlign::Shift(l.resolve(env.font_size))
        }
    })
}

fn parse_shadow_list(raw: &str, env: &ValueEnv) -> Option<Vec<Shadow>> {
    let mut shadows = Vec::new();
    for part in split_commas(raw) {
        let words: Vec<&str> = top_level_parts(&part);
        let mut inset = false;
        let mut color: Option<Color> = None;
        let mut lengths: Vec<f32> = Vec::new();
        for w in words {
            if w.eq_ignore_ascii_case("inset") {
                inset = true;
                continue;
            }
            if let Some(c) = parse_color_str(w, env) {
                color = Some(c);
                continue;
            }
            if let Some(l) = parse_lenpct_str(w, env) {
                lengths.push(l.resolve(0.0));
            }
        }
        if lengths.len() < 2 {
            continue;
        }
        shadows.push(Shadow {
            color: color.unwrap_or(Color::from_rgba8(0, 0, 0, 0)),
            x: lengths[0],
            y: lengths[1],
            blur: lengths.get(2).copied().unwrap_or(0.0),
            spread: lengths.get(3).copied().unwrap_or(0.0),
            inset,
        });
    }
    if shadows.is_empty() {
        None
    } else {
        Some(shadows)
    }
}

fn parse_angle(s: &str) -> Option<f32> {
    let t = s.trim().to_ascii_lowercase();
    let v: f32 = t
        .trim_end_matches(|c: char| c.is_ascii_alphabetic())
        .parse()
        .ok()?;
    let deg = if t.ends_with("rad") {
        v * 180.0 / std::f32::consts::PI
    } else if t.ends_with("turn") {
        v * 360.0
    } else if t.ends_with("grad") {
        v * 0.9
    } else {
        v
    };
    Some(deg * std::f32::consts::PI / 180.0)
}

fn parse_lenpct_fn(inner: &mut Parser, env: &ValueEnv) -> Option<LenPct> {
    parse_lenpct(inner, env)
}

fn parse_transform_prop(prop: &PropertyId, raw: &str, env: &ValueEnv) -> Option<TransformList> {
    use PropertyId::*;
    let t = raw.trim();
    if t.eq_ignore_ascii_case("none") {
        return Some(TransformList(Vec::new()));
    }
    if *prop == Translate {
        // translate: x y?
        let parts: Vec<&str> = top_level_parts(t);
        let x = parse_lenpct_str(parts.first()?, env)?;
        let y = parts
            .get(1)
            .and_then(|s| parse_lenpct_str(s, env))
            .unwrap_or(LenPct::Px(0.0));
        return Some(TransformList(vec![TransformFn::Translate { x, y }]));
    }
    if *prop == Rotate {
        let a = parse_angle(t)?;
        return Some(TransformList(vec![TransformFn::Rotate(a)]));
    }
    if *prop == Scale {
        let parts: Vec<&str> = top_level_parts(t);
        let x = parse_number(parts.first()?).unwrap_or(1.0);
        let y = parts.get(1).and_then(|s| parse_number(s)).unwrap_or(x);
        return Some(TransformList(vec![TransformFn::Scale { x, y }]));
    }
    // transform: fn(...) fn(...) ...
    let mut fns = Vec::new();
    let mut parser = Parser::new(t);
    loop {
        parser.skip_whitespace();
        if parser.is_exhausted() {
            break;
        }
        let name = match parser.next() {
            Ok(cssparser::Token::Function(f)) => f.to_ascii_lowercase(),
            _ => break,
        };
        let _ = parser.parse_nested_block(|inner| {
            match name.as_str() {
                "translate" => {
                    let x = parse_lenpct_fn(inner, env).unwrap_or(LenPct::Px(0.0));
                    inner.skip_whitespace();
                    let y = if inner.is_exhausted() {
                        LenPct::Px(0.0)
                    } else if inner.try_parse(|p| p.expect_comma()).is_ok() {
                        parse_lenpct_fn(inner, env).unwrap_or(LenPct::Px(0.0))
                    } else {
                        parse_lenpct_fn(inner, env).unwrap_or(LenPct::Px(0.0))
                    };
                    fns.push(TransformFn::Translate { x, y });
                }
                "translatex" | "translate3d" | "translatez" => {
                    let x = parse_lenpct_fn(inner, env).unwrap_or(LenPct::Px(0.0));
                    let y = if name == "translatex" {
                        LenPct::Px(0.0)
                    } else if inner.try_parse(|p| p.expect_comma()).is_ok() {
                        parse_lenpct_fn(inner, env).unwrap_or(LenPct::Px(0.0))
                    } else {
                        LenPct::Px(0.0)
                    };
                    fns.push(TransformFn::Translate { x, y });
                }
                "translatey" => {
                    let y = parse_lenpct_fn(inner, env).unwrap_or(LenPct::Px(0.0));
                    fns.push(TransformFn::Translate {
                        x: LenPct::Px(0.0),
                        y,
                    });
                }
                "scale" | "scale3d" => {
                    let x = parse_number(&next_tokens(inner)).unwrap_or(1.0);
                    inner.skip_whitespace();
                    let y = if inner.is_exhausted() {
                        x
                    } else {
                        parse_number(&next_tokens(inner)).unwrap_or(x)
                    };
                    fns.push(TransformFn::Scale { x, y });
                }
                "scalex" => fns.push(TransformFn::Scale {
                    x: parse_number(&next_tokens(inner)).unwrap_or(1.0),
                    y: 1.0,
                }),
                "scaley" => fns.push(TransformFn::Scale {
                    x: 1.0,
                    y: parse_number(&next_tokens(inner)).unwrap_or(1.0),
                }),
                "rotate" | "rotatez" | "rotate3d" => {
                    if name == "rotate3d" {
                        // rotate3d(x, y, z, angle): only z-rotation supported
                        let _ = next_tokens(inner);
                        let _ = next_tokens(inner);
                        let _ = next_tokens(inner);
                        let a = parse_angle(&next_tokens(inner)).unwrap_or(0.0);
                        fns.push(TransformFn::Rotate(a));
                    } else {
                        let a = parse_angle(&next_tokens(inner)).unwrap_or(0.0);
                        fns.push(TransformFn::Rotate(a));
                    }
                }
                "skew" | "skewx" | "skewy" => {
                    let x = parse_angle(&next_tokens(inner)).unwrap_or(0.0);
                    let y = if name == "skew" {
                        next_tokens(inner);
                        parse_angle(&{
                            let t = next_tokens(inner);
                            t
                        })
                        .unwrap_or(0.0)
                    } else {
                        0.0
                    };
                    fns.push(TransformFn::Skew { x, y });
                }
                "matrix" => {
                    let m: Vec<f32> = (0..6)
                        .filter_map(|_| parse_number(&next_tokens(inner)))
                        .collect();
                    if m.len() == 6 {
                        fns.push(TransformFn::Matrix {
                            a: m[0],
                            b: m[1],
                            c: m[2],
                            d: m[3],
                            e: m[4],
                            f: m[5],
                        });
                    }
                }
                "perspective" => {
                    // v0.1: ignored (flattened)
                    let _ = next_tokens(inner);
                }
                _ => {}
            }
            Ok::<(), cssparser::ParseError<()>>(())
        });
    }
    Some(TransformList(fns))
}

fn parse_filter_list(raw: &str, env: &ValueEnv) -> Option<Vec<FilterFn>> {
    let t = raw.trim();
    if t.eq_ignore_ascii_case("none") {
        return Some(Vec::new());
    }
    let mut fns = Vec::new();
    let mut parser = Parser::new(t);
    loop {
        parser.skip_whitespace();
        if parser.is_exhausted() {
            break;
        }
        let name = match parser.next() {
            Ok(cssparser::Token::Function(f)) => f.to_ascii_lowercase(),
            _ => break,
        };
        let _ = parser.parse_nested_block(|inner| {
            let arg = next_tokens(inner);
            let num = parse_number(&arg);
            let is_pct = arg.trim().ends_with('%');
            let pct = |n: Option<f32>| n.map(|v| if is_pct { v / 100.0 } else { v });
            match name.as_str() {
                "blur" => fns.push(FilterFn::Blur(num.unwrap_or(0.0))),
                "brightness" => fns.push(FilterFn::Brightness(pct(num).unwrap_or(1.0))),
                "contrast" => fns.push(FilterFn::Contrast(pct(num).unwrap_or(1.0))),
                "saturate" => fns.push(FilterFn::Saturate(pct(num).unwrap_or(1.0))),
                "grayscale" => fns.push(FilterFn::Grayscale(pct(num).unwrap_or(1.0))),
                "sepia" => fns.push(FilterFn::Sepia(pct(num).unwrap_or(1.0))),
                "invert" => fns.push(FilterFn::Invert(pct(num).unwrap_or(1.0))),
                "opacity" => fns.push(FilterFn::Opacity(pct(num).unwrap_or(1.0))),
                "hue-rotate" => fns.push(FilterFn::HueRotate(parse_angle(&arg).unwrap_or(0.0))),
                "drop-shadow" => {
                    // drop-shadow(x y blur color)
                    let mut color = None;
                    let mut lengths = Vec::new();
                    for w in arg.split_ascii_whitespace() {
                        if let Some(c) = parse_color_str(w, env) {
                            color = Some(c);
                        } else if let Some(l) = parse_lenpct_str(w, env) {
                            lengths.push(l.resolve(0.0));
                        }
                    }
                    let _ = &mut color;
                    let _ = lengths;
                    // v0.1: approximated as blur+brightness no-op; full support
                    // needs a separate render pass.
                }
                _ => {}
            }
            Ok::<(), cssparser::ParseError<()>>(())
        });
    }
    Some(fns)
}

fn parse_clip_path(raw: &str, _env: &ValueEnv) -> Option<ClipPath> {
    let t = raw.trim();
    if t.eq_ignore_ascii_case("none") {
        return None;
    }
    let mut parser = Parser::new(t);
    let name = match parser.next().ok()? {
        cssparser::Token::Function(f) => f.to_ascii_lowercase(),
        _ => return None,
    };
    let mut args = Vec::new();
    let _ = parser.parse_nested_block(|inner| {
        loop {
            inner.skip_whitespace();
            if inner.is_exhausted() {
                break;
            }
            let before = inner.state();
            let tok = match inner.next_including_whitespace_and_comments() {
                Ok(t) => t,
                Err(_) => break,
            };
            match tok {
                cssparser::Token::Comma => continue,
                cssparser::Token::Percentage { unit_value, .. } => {
                    args.push(LenPct::Pct(*unit_value as f32));
                }
                cssparser::Token::Dimension { value, .. } => {
                    args.push(LenPct::Px(*value as f32));
                }
                cssparser::Token::Number { value, .. } => {
                    args.push(LenPct::Pct(*value as f32));
                }
                cssparser::Token::Ident(ref id) if id.eq_ignore_ascii_case("at") => {
                    // "at x y" — parse two more values as center (v0.1 keeps first two)
                    continue;
                }
                _ => {
                    inner.reset(&before);
                    while inner.next_including_whitespace_and_comments().is_ok() {}
                }
            }
        }
        Ok::<(), cssparser::ParseError<()>>(())
    });
    let take = |i: usize, d: LenPct| args.get(i).copied().unwrap_or(d);
    Some(match name.as_str() {
        "inset" => ClipPath::Inset(
            take(0, LenPct::Px(0.0)),
            take(1, LenPct::Px(0.0)),
            take(2, LenPct::Px(0.0)),
            take(3, take(1, LenPct::Px(0.0))),
        ),
        "circle" => ClipPath::Circle {
            radius: take(0, LenPct::Pct(50.0)),
            x: take(1, LenPct::Pct(50.0)),
            y: take(2, LenPct::Pct(50.0)),
        },
        "ellipse" => ClipPath::Ellipse {
            rx: take(0, LenPct::Pct(50.0)),
            ry: take(1, LenPct::Pct(50.0)),
            x: take(2, LenPct::Pct(50.0)),
            y: take(3, LenPct::Pct(50.0)),
        },
        "polygon" => {
            let mut pts = Vec::new();
            let mut i = 0;
            while i + 1 < args.len() {
                pts.push((args[i], args[i + 1]));
                i += 2;
            }
            ClipPath::Polygon(pts)
        }
        _ => return None,
    })
}

fn parse_font_families(raw: &str) -> Vec<String> {
    split_commas(raw)
        .into_iter()
        .map(|f| {
            f.trim()
                .trim_matches('"')
                .trim_matches('\'')
                .to_ascii_lowercase()
        })
        .collect()
}

fn parse_flex_shorthand(raw: &str, env: &ValueEnv) -> Option<ParsedValue> {
    let words: Vec<&str> = top_level_parts(raw);
    let mut grow = 0.0;
    let mut shrink = 1.0;
    let mut basis = Length::Auto;
    for w in &words {
        if w.eq_ignore_ascii_case("auto") {
            grow = 1.0;
            basis = Length::Auto;
        } else if w.eq_ignore_ascii_case("none") {
            grow = 0.0;
            shrink = 0.0;
            basis = Length::Auto;
        } else if let Some(n) = parse_number(w) {
            if grow == 0.0 && basis == Length::Auto {
                grow = n;
            } else {
                shrink = n;
            }
        } else if let Some(l) = parse_length_auto(w, env) {
            basis = l;
        }
    }
    Some(ParsedValue::Flex(grow, shrink, basis))
}

fn parse_time(s: &str) -> f32 {
    let t = s.trim().to_ascii_lowercase();
    let v: f32 = t
        .trim_end_matches(|c: char| c.is_ascii_alphabetic())
        .parse()
        .unwrap_or(0.0);
    if t.ends_with("ms") {
        v / 1000.0
    } else {
        v
    }
}

pub fn parse_easing(s: &str) -> Easing {
    let t = s.trim().to_ascii_lowercase();
    match t.as_str() {
        "linear" => Easing::Linear,
        "ease" => Easing::Ease,
        "ease-in" => Easing::EaseIn,
        "ease-out" => Easing::EaseOut,
        "ease-in-out" => Easing::EaseInOut,
        _ => {
            if t.starts_with("cubic-bezier(") {
                let inner = t.trim_start_matches("cubic-bezier(").trim_end_matches(')');
                let vals: Vec<f32> = inner
                    .split(',')
                    .filter_map(|v| v.trim().parse::<f32>().ok())
                    .collect();
                if vals.len() == 4 {
                    Easing::CubicBezier(vals[0], vals[1], vals[2], vals[3])
                } else {
                    Easing::Ease
                }
            } else if t.starts_with("steps(") {
                let inner = t.trim_start_matches("steps(").trim_end_matches(')');
                let mut count = 1u32;
                let mut jump_end = true;
                let mut jump_start = false;
                for (i, part) in inner.split(',').enumerate() {
                    let p = part.trim();
                    if i == 0 {
                        count = p.parse::<u32>().unwrap_or(1).max(1);
                    } else {
                        match p {
                            "jump-start" => {
                                jump_start = true;
                                jump_end = false;
                            }
                            "jump-end" => {
                                jump_end = true;
                                jump_start = false;
                            }
                            "jump-none" => {
                                jump_start = false;
                                jump_end = false;
                            }
                            "jump-both" => {
                                jump_start = true;
                                jump_end = true;
                            }
                            "start" => {
                                jump_start = true;
                                jump_end = false;
                            }
                            "end" => {
                                jump_end = true;
                                jump_start = false;
                            }
                            _ => {}
                        }
                    }
                }
                Easing::Steps {
                    count,
                    jump_end,
                    jump_start,
                }
            } else {
                Easing::Ease
            }
        }
    }
}

fn parse_transition_shorthand(raw: &str) -> Option<ParsedValue> {
    let mut specs = Vec::new();
    for part in split_commas(raw) {
        let mut spec = TransitionSpec {
            property: "all".to_string(),
            duration: 0.0,
            easing: Easing::Ease,
            delay: 0.0,
        };
        let mut have_dur = false;
        for w in top_level_parts(&part) {
            if w.contains('s')
                && parse_time(w) > 0.0
                && parse_number(&w.trim_end_matches(['s', 'm'])).is_some()
            {
                if have_dur {
                    spec.delay = parse_time(w);
                } else {
                    spec.duration = parse_time(w);
                    have_dur = true;
                }
            } else if w.eq_ignore_ascii_case("linear")
                || w.eq_ignore_ascii_case("ease")
                || w.starts_with("ease-")
                || w.starts_with("cubic-bezier(")
                || w.starts_with("steps(")
            {
                spec.easing = parse_easing(w);
            } else {
                spec.property = w.to_string();
            }
        }
        specs.push(spec);
    }
    Some(ParsedValue::Transition(specs))
}

fn parse_animation_prop(prop: &PropertyId, raw: &str) -> Option<ParsedValue> {
    use PropertyId::*;
    let mut specs = Vec::new();
    for part in split_commas(raw) {
        let mut spec = AnimationSpec::default();
        let mut have_dur = false;
        let mut have_name = false;
        for w in top_level_parts(&part) {
            if w.contains('s') && parse_number(&w.trim_end_matches(['s', 'm'])).is_some() {
                if have_dur {
                    spec.delay = parse_time(w);
                } else {
                    spec.duration = parse_time(w);
                    have_dur = true;
                }
                continue;
            }
            if w.eq_ignore_ascii_case("infinite") {
                spec.iteration = ANIM_INFINITE;
                continue;
            }
            if let Ok(n) = w.parse::<f32>() {
                spec.iteration = n;
                continue;
            }
            let lw = w.to_ascii_lowercase();
            match lw.as_str() {
                "linear" | "ease" | "ease-in" | "ease-out" | "ease-in-out"
                    if have_name || !looks_like_name(w) =>
                {
                    spec.easing = parse_easing(w);
                }
                "alternate" => spec.direction = AnimDirection::Alternate,
                "reverse" => spec.direction = AnimDirection::Reverse,
                "alternate-reverse" => spec.direction = AnimDirection::AlternateReverse,
                "normal" if have_name => {}
                "forwards" => spec.fill = AnimFill::Forwards,
                "backwards" => spec.fill = AnimFill::Backwards,
                "both" => spec.fill = AnimFill::Both,
                "none" if have_name => spec.fill = AnimFill::None,
                "running" => spec.play_state = AnimPlayState::Running,
                "paused" => spec.play_state = AnimPlayState::Paused,
                "ease" | "ease-in" | "ease-out" | "ease-in-out" | "linear" => {
                    spec.easing = parse_easing(w);
                }
                _ => {
                    if !have_name {
                        spec.name = w.to_string();
                        have_name = true;
                    } else {
                        spec.easing = parse_easing(w);
                    }
                }
            }
        }
        if let AnimationName
        | AnimationDuration
        | AnimationTimingFunction
        | AnimationDelay
        | AnimationIterationCount
        | AnimationDirection
        | AnimationFillMode
        | AnimationPlayState = prop
        {
            // Longhand: override the parsed spec field directly.
            match prop {
                AnimationName => spec.name = raw.trim().to_string(),
                AnimationDuration => spec.duration = parse_time(raw),
                AnimationTimingFunction => spec.easing = parse_easing(raw),
                AnimationDelay => spec.delay = parse_time(raw),
                AnimationIterationCount => {
                    spec.iteration = if raw.trim().eq_ignore_ascii_case("infinite") {
                        ANIM_INFINITE
                    } else {
                        parse_number(raw).unwrap_or(1.0)
                    }
                }
                AnimationDirection => {
                    spec.direction = match raw.trim().to_ascii_lowercase().as_str() {
                        "reverse" => AnimDirection::Reverse,
                        "alternate" => AnimDirection::Alternate,
                        "alternate-reverse" => AnimDirection::AlternateReverse,
                        _ => AnimDirection::Normal,
                    }
                }
                AnimationFillMode => {
                    spec.fill = match raw.trim().to_ascii_lowercase().as_str() {
                        "forwards" => AnimFill::Forwards,
                        "backwards" => AnimFill::Backwards,
                        "both" => AnimFill::Both,
                        _ => AnimFill::None,
                    }
                }
                AnimationPlayState => {
                    spec.play_state = if raw.trim().eq_ignore_ascii_case("paused") {
                        AnimPlayState::Paused
                    } else {
                        AnimPlayState::Running
                    }
                }
                _ => {}
            }
        }
        // Shorthand parts must carry a name; animation-* longhands have none —
        // their spec patch (cascade in style.rs) reads only the relevant
        // field. Rejecting them here would silently drop `animation-delay`
        // etc. after an `animation:` shorthand.
        let is_longhand = !matches!(prop, Animation);
        if !spec.name.is_empty() || is_longhand {
            specs.push(spec);
        }
    }
    if specs.is_empty() {
        None
    } else {
        Some(ParsedValue::Animations(specs))
    }
}

fn looks_like_name(w: &str) -> bool {
    !w.contains('-') || w.starts_with("--")
}

fn parse_grid_template(raw: &str, env: &ValueEnv) -> Option<GridTemplate> {
    // v0.1: supports lengths, %, fr, auto, min-content, max-content, minmax(),
    // repeat(n | auto-fill | auto-fit, tracks), and named-area strings are ignored.
    if raw.contains('"') {
        // grid-template with named areas: parse the track list after the strings.
        let after: String = raw
            .split('"')
            .enumerate()
            .filter(|(i, _)| i % 2 == 0)
            .map(|(_, s)| s)
            .collect();
        return parse_grid_template(after.trim(), env);
    }
    let mut tracks = Vec::new();
    let mut parser = Parser::new(raw);
    loop {
        parser.skip_whitespace();
        if parser.is_exhausted() {
            break;
        }
        let before = parser.state();
        let tok = match parser.next() {
            Ok(t) => t,
            Err(_) => break,
        };
        match tok {
            cssparser::Token::Function(ref f) if f.eq_ignore_ascii_case("repeat") => {
                let mut count = RepeatCount::N(1);
                let mut inner_tracks = Vec::new();
                let _ = parser.parse_nested_block(|inner| {
                    inner.skip_whitespace();
                    // count
                    if let Ok(t) = inner.next() {
                        match t {
                            cssparser::Token::Number { value, .. } => {
                                count = RepeatCount::N((*value).max(0.0) as u32)
                            }
                            cssparser::Token::Ident(ref id)
                                if id.eq_ignore_ascii_case("auto-fill") =>
                            {
                                count = RepeatCount::AutoFill
                            }
                            cssparser::Token::Ident(ref id)
                                if id.eq_ignore_ascii_case("auto-fit") =>
                            {
                                count = RepeatCount::AutoFit
                            }
                            _ => {}
                        }
                    }
                    let _ = inner.try_parse(|p| p.expect_comma());
                    // track list (possibly multiple, space separated)
                    loop {
                        inner.skip_whitespace();
                        if inner.is_exhausted() {
                            break;
                        }
                        let before2 = inner.state();
                        match parse_track(inner, env) {
                            Some(t) => inner_tracks.push(t),
                            None => {
                                inner.reset(&before2);
                                while inner.next_including_whitespace_and_comments().is_ok() {}
                                break;
                            }
                        }
                    }
                    Ok::<(), cssparser::ParseError<()>>(())
                });
                tracks.push(Track::Repeat {
                    count,
                    tracks: inner_tracks,
                });
            }
            cssparser::Token::SquareBracketBlock => {
                // named line: ignore
                let _ = parser.parse_nested_block(|_| Ok::<(), cssparser::ParseError<()>>(()));
            }
            _ => {
                parser.reset(&before);
                match parse_track(&mut parser, env) {
                    Some(t) => tracks.push(t),
                    None => {
                        parser.reset(&before);
                        while parser.next_including_whitespace_and_comments().is_ok() {}
                    }
                }
            }
        }
    }
    if tracks.is_empty() {
        None
    } else {
        Some(GridTemplate { tracks })
    }
}

fn parse_track(parser: &mut Parser, env: &ValueEnv) -> Option<Track> {
    parser.skip_whitespace();
    let tok = parser.next().ok()?;
    Some(match tok {
        cssparser::Token::Dimension {
            value, ref unit, ..
        } => {
            if unit.eq_ignore_ascii_case("fr") {
                // `1fr` is a Dimension token with the unit "fr" — treating it
                // as a length turned every flexible grid track into 1px.
                Track::Fr(*value as f32)
            } else {
                Track::Px(*value as f32)
            }
        }
        cssparser::Token::Percentage { unit_value, .. } => Track::Pct(*unit_value as f32),
        // A bare number in a track list is only valid as the special-case
        // unitless zero (`minmax(0, 1fr)`); cssparser reports it as Number.
        cssparser::Token::Number { value, .. } => Track::Px(*value as f32),
        cssparser::Token::Ident(ref id) => {
            let l = id.to_ascii_lowercase();
            match l.as_str() {
                "auto" => Track::Auto,
                "min-content" => Track::MinContent,
                "max-content" => Track::MaxContent,
                _ => return None,
            }
        }
        cssparser::Token::Function(ref f) if f.eq_ignore_ascii_case("minmax") => {
            let mut lo = Track::Auto;
            let mut hi = Track::Auto;
            let _ = parser.parse_nested_block(|inner| {
                lo = parse_track(inner, env).unwrap_or(Track::Auto);
                let _ = inner.try_parse(|p| p.expect_comma());
                hi = parse_track(inner, env).unwrap_or(Track::Auto);
                Ok::<(), cssparser::ParseError<()>>(())
            });
            Track::Minmax(Box::new(lo), Box::new(hi))
        }
        cssparser::Token::Function(ref f) if f.eq_ignore_ascii_case("fit-content") => {
            let _ = parser.parse_nested_block(|_| Ok::<(), cssparser::ParseError<()>>(()));
            Track::Auto
        }
        _ => return None,
    })
}

fn parse_grid_line(raw: &str) -> Option<GridPlacement> {
    let one = |s: &str| -> Option<GridLine> {
        let t = s.trim().to_ascii_lowercase();
        if t == "auto" || t.is_empty() {
            return Some(GridLine::Auto);
        }
        if let Some(rest) = t.strip_prefix("span") {
            let n = rest.trim().parse::<u32>().unwrap_or(1).max(1);
            return Some(GridLine::Span(n));
        }
        // Named lines ("col-start") are not supported: treat as auto.
        t.parse::<i32>()
            .ok()
            .map(GridLine::Line)
            .or(Some(GridLine::Auto))
    };
    if raw.contains('/') {
        let (a, b) = raw.split_once('/')?;
        Some(GridPlacement {
            start: one(a)?,
            end: one(b)?,
        })
    } else {
        Some(GridPlacement {
            start: one(raw)?,
            end: GridLine::Auto,
        })
    }
}
