//! CSS value types shared by parsing, cascade, animation and paint.

use peniko::color::{AlphaColor, ColorSpaceTag, Srgb};

pub type Color = AlphaColor<Srgb>;

/// Length-percentage-auto, the workhorse value type.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Length {
    Px(f32),
    Pct(f32),
    Auto,
}

impl Length {
    pub fn px(v: f32) -> Self {
        Length::Px(v)
    }
    pub fn zero() -> Self {
        Length::Px(0.0)
    }
    /// Resolve against a basis; percentages resolve against `basis`.
    pub fn resolve(&self, basis: f32) -> Option<f32> {
        match self {
            Length::Px(v) => Some(*v),
            Length::Pct(p) => Some(*p * basis),
            Length::Auto => None,
        }
    }
}

/// Length-percentage (no auto).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LenPct {
    Px(f32),
    Pct(f32),
}

impl LenPct {
    pub fn resolve(&self, basis: f32) -> f32 {
        match self {
            LenPct::Px(v) => *v,
            LenPct::Pct(p) => *p * basis,
        }
    }
}

/// Line-height per CSS: number × font-size, or absolute px.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LineHeight {
    Normal,
    Factor(f32),
    Px(f32),
}

/// A CSS gradient descriptor (parsed; geometry finalized at paint time).
#[derive(Debug, Clone, PartialEq)]
pub struct GradientDesc {
    pub kind: GradientKind,
    pub stops: Vec<(f32, Color)>,
    /// Color space used for interpolation between stops (oklab default for modern CSS).
    pub interp: ColorSpaceTag,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GradientKind {
    /// angle in radians (CSS `to right` = 0, up = 90deg), measured from north, clockwise.
    Linear {
        angle: f32,
    },
    Radial {
        shape_pct: (f32, f32),
    },
    Conic {
        angle: f32,
    },
}

/// One background layer.
#[derive(Debug, Clone, PartialEq)]
pub enum BackgroundImage {
    Url(String),
    Gradient(GradientDesc),
}

/// `background-size` for one layer.
#[derive(Debug, Clone, PartialEq)]
pub enum BgSize {
    /// auto auto
    Auto,
    Contain,
    Cover,
    /// explicit (width, height); each component may be auto
    Explicit(BgDim, BgDim),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BgDim {
    Auto,
    LenPct(LenPct),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BgRepeat {
    Repeat,
    RepeatX,
    RepeatY,
    NoRepeat,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BackgroundLayer {
    pub color: Option<Color>,
    pub image: Option<BackgroundImage>,
    pub size: BgSize,
    /// (x, y) position percentages/lengths
    pub position: [LenPct; 2],
    pub repeat: BgRepeat,
}

impl BackgroundLayer {
    pub fn color_only(color: Option<Color>) -> Self {
        BackgroundLayer {
            color,
            image: None,
            size: BgSize::Auto,
            position: [LenPct::Pct(0.0), LenPct::Pct(0.0)],
            repeat: BgRepeat::Repeat,
        }
    }
}

/// `border-style` per CSS borders & backgrounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorderStyleKind {
    None,
    Hidden,
    Solid,
    Double,
    Dotted,
    Dashed,
    Groove,
    Ridge,
    Inset,
    Outset,
}

impl BorderStyleKind {
    /// Whether the style paints at all (none/hidden remove the border).
    pub fn paints(self) -> bool {
        !matches!(self, BorderStyleKind::None | BorderStyleKind::Hidden)
    }
}

/// CSS `vertical-align` for inline runs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VAlign {
    Baseline,
    Sub,
    Super,
    Top,
    Bottom,
    Middle,
    TextTop,
    TextBottom,
    /// Length/percentage shift in px (percentage resolved against line-height).
    Shift(f32),
}

/// Resolved `list-style-type` subset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListStyle {
    None,
    Disc,
    Circle,
    Square,
    Decimal,
}

/// CSS calc() expression, kept symbolic so %-bases resolve at use time.
#[derive(Debug, Clone, PartialEq)]
pub enum CalcExpr {
    /// Resolved length (all relative units already applied at parse).
    Px(f32),
    /// Percentage of the property's basis.
    Pct(f32),
    Add(Box<CalcExpr>, Box<CalcExpr>),
    Sub(Box<CalcExpr>, Box<CalcExpr>),
    Mul(Box<CalcExpr>, f32),
    Div(Box<CalcExpr>, f32),
    Min(Box<CalcExpr>, Box<CalcExpr>),
    Max(Box<CalcExpr>, Box<CalcExpr>),
}

impl CalcExpr {
    /// Evaluate against a % basis in px.
    pub fn eval(&self, basis: f32) -> f32 {
        match self {
            CalcExpr::Px(v) => *v,
            CalcExpr::Pct(p) => p * basis,
            CalcExpr::Add(a, b) => a.eval(basis) + b.eval(basis),
            CalcExpr::Sub(a, b) => a.eval(basis) - b.eval(basis),
            CalcExpr::Mul(a, s) => a.eval(basis) * s,
            CalcExpr::Div(a, s) => {
                if s.abs() < f32::EPSILON {
                    0.0
                } else {
                    a.eval(basis) / s
                }
            }
            CalcExpr::Min(a, b) => a.eval(basis).min(b.eval(basis)),
            CalcExpr::Max(a, b) => a.eval(basis).max(b.eval(basis)),
        }
    }
    /// If the expression is a pure percentage, return it.
    pub fn as_pct(&self) -> Option<f32> {
        match self {
            CalcExpr::Pct(p) => Some(*p),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Shadow {
    pub color: Color,
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub spread: f32,
    pub inset: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TransformFn {
    Translate {
        x: LenPct,
        y: LenPct,
    },
    TranslateX(LenPct),
    TranslateY(LenPct),
    Scale {
        x: f32,
        y: f32,
    },
    Rotate(f32), // radians
    Skew {
        x: f32,
        y: f32,
    }, // radians
    Matrix {
        a: f32,
        b: f32,
        c: f32,
        d: f32,
        e: f32,
        f: f32,
    },
}

/// 3D function names are accepted and flattened to their 2D projection for now
/// (translate3d → translate, rotate3d(0,0,θ) → rotate; rotateX/Y/3D perspective
/// are tier-2 with preserve-3d).
#[derive(Debug, Clone, PartialEq)]
pub enum TransformFn3D {
    TranslateZ(f32),
    RotateX(f32),
    RotateY(f32),
    Perspective(f32),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct TransformList(pub Vec<TransformFn>);

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FilterFn {
    Blur(f32),
    Brightness(f32),
    Contrast(f32),
    Saturate(f32),
    Grayscale(f32),
    Sepia(f32),
    Invert(f32),
    Opacity(f32),
    HueRotate(f32),
}

/// Clip-path basic shapes.
#[derive(Debug, Clone, PartialEq)]
pub enum ClipPath {
    Inset(LenPct, LenPct, LenPct, LenPct), // top right bottom left
    Circle {
        radius: LenPct,
        x: LenPct,
        y: LenPct,
    },
    Ellipse {
        rx: LenPct,
        ry: LenPct,
        x: LenPct,
        y: LenPct,
    },
    Polygon(Vec<(LenPct, LenPct)>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Easing {
    Linear,
    Ease,
    EaseIn,
    EaseOut,
    EaseInOut,
    CubicBezier(f32, f32, f32, f32),
    Steps {
        count: u32,
        jump_end: bool,
        jump_start: bool,
    },
}

impl Easing {
    pub fn evaluate(&self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Easing::Linear => t,
            Easing::Ease => bezier_ease(0.25, 0.1, 0.25, 1.0, t),
            Easing::EaseIn => bezier_ease(0.42, 0.0, 1.0, 1.0, t),
            Easing::EaseOut => bezier_ease(0.0, 0.0, 0.58, 1.0, t),
            Easing::EaseInOut => bezier_ease(0.42, 0.0, 0.58, 1.0, t),
            Easing::CubicBezier(x1, y1, x2, y2) => bezier_ease(*x1, *y1, *x2, *y2, t),
            Easing::Steps {
                count,
                jump_end,
                jump_start,
            } => {
                let n = *count as f32;
                let stepped = (t * n).floor() / n;
                let mut s = stepped;
                if *jump_start && !*jump_end {
                    s = ((t * n).floor() + 1.0) / n;
                }
                s.clamp(0.0, 1.0)
            }
        }
    }
}

/// Solve cubic-bezier(x1,y1,x2,y2) for progress at time t (CSS timing functions).
pub fn bezier_ease(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    if !(0.0..=1.0).contains(&t) {
        return t.clamp(0.0, 1.0);
    }
    if x1 == y1 && x2 == y2 {
        return t; // linear
    }
    // Newton-Raphson on x, then evaluate y. 8 iterations is plenty.
    let cx = 3.0 * x1;
    let bx = 3.0 * (x2 - x1) - cx;
    let ax = 1.0 - cx - bx;
    let cy = 3.0 * y1;
    let by = 3.0 * (y2 - y1) - cy;
    let ay = 1.0 - cy - by;
    let sample_x = |s: f32| ((ax * s + bx) * s + cx) * s;
    let sample_dx = |s: f32| (3.0 * ax * s + 2.0 * bx) * s + cx;
    let mut s = t;
    for _ in 0..8 {
        let x = sample_x(s) - t;
        if x.abs() < 1e-6 {
            break;
        }
        let d = sample_dx(s);
        if d.abs() < 1e-6 {
            break;
        }
        s -= x / d;
    }
    s = s.clamp(0.0, 1.0);
    ((ay * s + by) * s + cy) * s
}

/// Interpolate two colors in Oklab (perceptually uniform — matches modern CSS
/// `oklab` interpolation which browsers use for color transitions).
pub fn lerp_color(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    if a.components
        .iter()
        .zip(b.components.iter())
        .all(|(x, y)| (x - y).abs() < 1e-9)
    {
        return a;
    }
    let a_lab = a.convert::<peniko::color::Oklab>();
    let b_lab = b.convert::<peniko::color::Oklab>();
    let comps: [f32; 4] = std::array::from_fn(|i| {
        a_lab.components[i] + (b_lab.components[i] - a_lab.components[i]) * t
    });
    let lab = AlphaColor::<peniko::color::Oklab>::new(comps);
    lab.convert::<Srgb>().clamp_alpha()
}

pub trait ClampAlpha {
    fn clamp_alpha(self) -> Self;
}
impl ClampAlpha for Color {
    fn clamp_alpha(self) -> Self {
        let mut c = self.components;
        for v in c.iter_mut().take(3) {
            *v = v.clamp(0.0, 1.0);
        }
        c[3] = c[3].clamp(0.0, 1.0);
        Color::new(c)
    }
}

/// Linear interpolation of an f32 pair.
pub fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Interpolate a Length pair (mismatched units interpolate in resolved px against basis).
pub fn lerp_length(a: &Length, b: &Length, t: f32, basis: f32) -> Length {
    match (a, b) {
        (Length::Px(x), Length::Px(y)) => Length::Px(lerp_f32(*x, *y, t)),
        (Length::Pct(x), Length::Pct(y)) => Length::Pct(lerp_f32(*x, *y, t)),
        _ => {
            let av = a.resolve(basis).unwrap_or(0.0);
            let bv = b.resolve(basis).unwrap_or(0.0);
            Length::Px(lerp_f32(av, bv, t))
        }
    }
}

pub fn lerp_lenpct(a: &LenPct, b: &LenPct, t: f32, basis: f32) -> LenPct {
    match (a, b) {
        (LenPct::Px(x), LenPct::Px(y)) => LenPct::Px(lerp_f32(*x, *y, t)),
        (LenPct::Pct(x), LenPct::Pct(y)) => LenPct::Pct(lerp_f32(*x, *y, t)),
        _ => LenPct::Px(lerp_f32(a.resolve(basis), b.resolve(basis), t)),
    }
}

/// Interpolate shadows pairwise (CSS spec behavior; missing entries use transparent zero).
pub fn lerp_shadows(a: &[Shadow], b: &[Shadow], t: f32) -> Vec<Shadow> {
    let n = a.len().max(b.len());
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let zero = Shadow {
            color: Color::from_rgba8(0, 0, 0, 0),
            x: 0.0,
            y: 0.0,
            blur: 0.0,
            spread: 0.0,
            inset: false,
        };
        let sa = a.get(i).unwrap_or(&zero);
        let sb = b.get(i).unwrap_or(&zero);
        let mut inset = sa.inset;
        if sa.inset != sb.inset {
            // Different inset-ness can't interpolate: jump at t=0.5 (per spec).
            inset = if t < 0.5 { sa.inset } else { sb.inset };
        }
        out.push(Shadow {
            color: lerp_color(sa.color, sb.color, t),
            x: lerp_f32(sa.x, sb.x, t),
            y: lerp_f32(sa.y, sb.y, t),
            blur: lerp_f32(sa.blur, sb.blur, t),
            spread: lerp_f32(sa.spread, sb.spread, t),
            inset,
        });
    }
    out
}

/// Decompose a 2D affine matrix into [translate_x, translate_y, rotate, scale_x,
/// scale_y, skew_angle(rad)], matching the CSS transform model M = T·R·SkewX·S
/// (kurbo is row-vector convention: x' = a·x + c·y + e).
pub fn decompose_affine(m: &kurbo::Affine) -> [f32; 6] {
    let [a, b, c, d, e, f] = m.as_coeffs();
    let (a, b, c, d) = (a as f32, b as f32, c as f32, d as f32);
    let rotate = b.atan2(a);
    let (cos, sin) = (rotate.cos(), rotate.sin());
    let scale_x = (a * a + b * b).sqrt();
    // sy = d·cosθ − c·sinθ  (works even with skew present, see compose)
    let scale_y = if (scale_x.abs() < 1e-9) && (c.abs() < 1e-9) && (d.abs() < 1e-9) {
        0.0
    } else {
        d * cos - c * sin
    };
    let skew = if scale_y.abs() > 1e-9 && cos.abs() > 1e-9 {
        (c / scale_y + sin) / cos
    } else {
        0.0
    };
    [e as f32, f as f32, rotate, scale_x, scale_y, skew.atan()]
}

/// Rebuild an affine from decomposed parts (inverse of `decompose_affine`).
pub fn compose_decomposed(parts: &[f32; 6]) -> kurbo::Affine {
    let (tx, ty, rot, sx, sy, skew) = (parts[0], parts[1], parts[2], parts[3], parts[4], parts[5]);
    let (cos, sin, tan) = (rot.cos(), rot.sin(), skew.tan());
    let a = sx * cos;
    let b = sx * sin;
    let c = (cos * tan - sin) * sy;
    let d = (sin * tan + cos) * sy;
    kurbo::Affine::new([a as f64, b as f64, c as f64, d as f64, tx as f64, ty as f64])
}

/// Interpolate two affines by decomposing (CSS-correct for rotate/scale/skew).
pub fn lerp_affine(a: &kurbo::Affine, b: &kurbo::Affine, t: f32) -> kurbo::Affine {
    let da = decompose_affine(a);
    let db = decompose_affine(b);
    // shortest-arc rotation
    let mut dr = db[2] - da[2];
    while dr > std::f32::consts::PI {
        dr -= 2.0 * std::f32::consts::PI;
    }
    while dr < -std::f32::consts::PI {
        dr += 2.0 * std::f32::consts::PI;
    }
    let mut out = [0.0f32; 6];
    for i in [0usize, 1, 3, 4, 5] {
        out[i] = lerp_f32(da[i], db[i], t);
    }
    out[2] = da[2] + dr * t;
    compose_decomposed(&out)
}
