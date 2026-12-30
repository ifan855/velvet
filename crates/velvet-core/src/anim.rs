//! Animations & transitions: the engine's animation timeline.
//!
//! Restyle chokepoint contract (css-transitions/css-animations):
//! `diff_and_start` is called after every cascade with (before-change style,
//! after-change style) per element; interrupted transitions retarget from the
//! current animated value. Keyframe animations apply per property on top of
//! the cascade (between author-normal and author-important, per cascade order).

use crate::decl::{AnimDirection, AnimFill, AnimationSpec, ParsedValue, ValueEnv, ANIM_INFINITE};
use crate::style::ComputedStyle;
use crate::values::{
    lerp_affine, lerp_color, lerp_f32, lerp_length, lerp_lenpct, lerp_shadows, Easing, LenPct,
    Length, LineHeight,
};
use std::collections::HashMap;

use crate::css::PropertyId;

#[derive(Debug, Clone)]
pub struct RunningTransition {
    pub prop: PropertyId,
    pub start_time: f64,
    pub delay: f32,
    pub duration: f32,
    pub easing: Easing,
    pub from: PropValue,
    pub to: PropValue,
}

/// A property value that can interpolate.
#[derive(Debug, Clone, PartialEq)]
pub enum PropValue {
    Num(f32),
    Length(Length),
    LenPct(LenPct),
    Color(crate::values::Color),
    Shadows(Vec<crate::values::Shadow>),
    Transform(crate::values::TransformList),
    LineHeight(LineHeight),
    FilterList(Vec<crate::values::FilterFn>),
    Discrete,
}

pub fn extract_prop(style: &ComputedStyle, prop: &PropertyId) -> PropValue {
    use PropertyId::*;
    match prop {
        Opacity => PropValue::Num(style.opacity),
        Width => PropValue::Length(style.width),
        Height => PropValue::Length(style.height),
        MinWidth => PropValue::Length(style.min_width),
        MinHeight => PropValue::Length(style.min_height),
        MaxWidth => PropValue::Length(style.max_width),
        MaxHeight => PropValue::Length(style.max_height),
        MarginTop => PropValue::Length(style.margin[0]),
        MarginRight => PropValue::Length(style.margin[1]),
        MarginBottom => PropValue::Length(style.margin[2]),
        MarginLeft => PropValue::Length(style.margin[3]),
        PaddingTop => PropValue::LenPct(style.padding[0]),
        PaddingRight => PropValue::LenPct(style.padding[1]),
        PaddingBottom => PropValue::LenPct(style.padding[2]),
        PaddingLeft => PropValue::LenPct(style.padding[3]),
        Top => PropValue::Length(style.inset[0]),
        Right => PropValue::Length(style.inset[1]),
        Bottom => PropValue::Length(style.inset[2]),
        Left => PropValue::Length(style.inset[3]),
        BorderRadius => PropValue::LenPct(style.radius[0]),
        Color => PropValue::Color(style.color),
        BackgroundColor => PropValue::Color(
            style
                .background
                .last()
                .and_then(|l| l.color)
                .unwrap_or(crate::values::Color::from_rgba8(0, 0, 0, 0)),
        ),
        BoxShadow => PropValue::Shadows(style.shadows.clone()),
        TextShadow => PropValue::Shadows(style.text_shadows.clone()),
        Transform | Translate | Rotate | Scale => PropValue::Transform(style.transform.clone()),
        FontSize => PropValue::Num(style.font_size),
        FontWeight => PropValue::Num(style.font_weight),
        LetterSpacing => PropValue::Num(style.letter_spacing),
        WordSpacing => PropValue::Num(style.word_spacing),
        LineHeight => PropValue::LineHeight(style.line_height),
        Filter => PropValue::FilterList(style.filters.clone()),
        BackdropFilter => PropValue::FilterList(style.backdrop_filters.clone()),
        ZIndex => PropValue::Num(style.z_index as f32),
        RowGap => PropValue::Length(style.row_gap),
        ColumnGap => PropValue::Length(style.column_gap),
        FlexGrow => PropValue::Num(style.flex_grow),
        FlexShrink => PropValue::Num(style.flex_shrink),
        FlexBasis => PropValue::Length(style.flex_basis),
        _ => PropValue::Discrete,
    }
}

/// Apply an animated property value onto a computed style (for transitions
/// mid-flight and keyframe evaluation).
pub fn apply_prop(style: &mut ComputedStyle, prop: &PropertyId, v: &PropValue) {
    use PropertyId::*;
    match (prop, v) {
        (Opacity, PropValue::Num(n)) => style.opacity = n.clamp(0.0, 1.0),
        (Width, PropValue::Length(l)) => style.width = *l,
        (Height, PropValue::Length(l)) => style.height = *l,
        (MinWidth, PropValue::Length(l)) => style.min_width = *l,
        (MinHeight, PropValue::Length(l)) => style.min_height = *l,
        (MaxWidth, PropValue::Length(l)) => style.max_width = *l,
        (MaxHeight, PropValue::Length(l)) => style.max_height = *l,
        (MarginTop, PropValue::Length(l)) => style.margin[0] = *l,
        (MarginRight, PropValue::Length(l)) => style.margin[1] = *l,
        (MarginBottom, PropValue::Length(l)) => style.margin[2] = *l,
        (MarginLeft, PropValue::Length(l)) => style.margin[3] = *l,
        (PaddingTop, PropValue::LenPct(l)) => style.padding[0] = *l,
        (PaddingRight, PropValue::LenPct(l)) => style.padding[1] = *l,
        (PaddingBottom, PropValue::LenPct(l)) => style.padding[2] = *l,
        (PaddingLeft, PropValue::LenPct(l)) => style.padding[3] = *l,
        (Top, PropValue::Length(l)) => style.inset[0] = *l,
        (Right, PropValue::Length(l)) => style.inset[1] = *l,
        (Bottom, PropValue::Length(l)) => style.inset[2] = *l,
        (Left, PropValue::Length(l)) => style.inset[3] = *l,
        (BorderRadius, PropValue::LenPct(l)) => {
            style.radius = [*l, *l, *l, *l];
        }
        (Color, PropValue::Color(c)) => style.color = *c,
        (BackgroundColor, PropValue::Color(c)) => {
            if let Some(top) = style.background.last_mut() {
                top.color = Some(*c);
            } else {
                style
                    .background
                    .push(crate::values::BackgroundLayer::color_only(Some(*c)));
            }
        }
        (BoxShadow, PropValue::Shadows(s)) => style.shadows = s.clone(),
        (TextShadow, PropValue::Shadows(s)) => style.text_shadows = s.clone(),
        (Transform | Translate | Rotate | Scale, PropValue::Transform(t)) => {
            style.transform = t.clone()
        }
        (FontSize, PropValue::Num(n)) => style.font_size = *n,
        (FontWeight, PropValue::Num(n)) => style.font_weight = *n,
        (LetterSpacing, PropValue::Num(n)) => style.letter_spacing = *n,
        (WordSpacing, PropValue::Num(n)) => style.word_spacing = *n,
        (LineHeight, PropValue::LineHeight(l)) => style.line_height = *l,
        (Filter, PropValue::FilterList(f)) => style.filters = f.clone(),
        (BackdropFilter, PropValue::FilterList(f)) => style.backdrop_filters = f.clone(),
        (ZIndex, PropValue::Num(n)) => style.z_index = *n as i32,
        (RowGap, PropValue::Length(l)) => style.row_gap = *l,
        (ColumnGap, PropValue::Length(l)) => style.column_gap = *l,
        (FlexGrow, PropValue::Num(n)) => style.flex_grow = *n,
        (FlexShrink, PropValue::Num(n)) => style.flex_shrink = *n,
        (FlexBasis, PropValue::Length(l)) => style.flex_basis = *l,
        _ => {}
    }
}

fn lerp_props(a: &PropValue, b: &PropValue, t: f32, basis: f32) -> PropValue {
    match (a, b) {
        (PropValue::Num(x), PropValue::Num(y)) => PropValue::Num(lerp_f32(*x, *y, t)),
        (PropValue::Length(x), PropValue::Length(y)) => {
            PropValue::Length(lerp_length(x, y, t, basis))
        }
        (PropValue::LenPct(x), PropValue::LenPct(y)) => {
            PropValue::LenPct(lerp_lenpct(x, y, t, basis))
        }
        (PropValue::Color(x), PropValue::Color(y)) => PropValue::Color(lerp_color(*x, *y, t)),
        (PropValue::Shadows(x), PropValue::Shadows(y)) => PropValue::Shadows(lerp_shadows(x, y, t)),
        (PropValue::Transform(x), PropValue::Transform(y)) => {
            let ma = transform_matrix(x, basis, basis);
            let mb = transform_matrix(y, basis, basis);
            PropValue::Transform(crate::values::TransformList(vec![])).blend_affine(&ma, &mb, t)
        }
        (PropValue::LineHeight(x), PropValue::LineHeight(y)) => {
            let av = match x {
                LineHeight::Normal => 1.2,
                LineHeight::Factor(f) => *f,
                LineHeight::Px(v) => *v,
            };
            let bv = match y {
                LineHeight::Normal => 1.2,
                LineHeight::Factor(f) => *f,
                LineHeight::Px(v) => *v,
            };
            PropValue::LineHeight(LineHeight::Factor(lerp_f32(av, bv, t)))
        }
        (PropValue::FilterList(x), PropValue::FilterList(y)) => {
            PropValue::FilterList(lerp_filters(x, y, t))
        }
        // Discrete: jump at 50% per spec.
        _ => {
            if t < 0.5 {
                a.clone()
            } else {
                b.clone()
            }
        }
    }
}

trait AffineBlend {
    fn blend_affine(self, a: &kurbo::Affine, b: &kurbo::Affine, t: f32) -> PropValue;
}
impl AffineBlend for PropValue {
    fn blend_affine(self, a: &kurbo::Affine, b: &kurbo::Affine, t: f32) -> PropValue {
        let lerped = lerp_affine(a, b, t);
        let [ka, kb, kc, kd, ke, kf] = lerped.as_coeffs();
        PropValue::Transform(crate::values::TransformList(vec![
            crate::values::TransformFn::Matrix {
                a: ka as f32,
                b: kb as f32,
                c: kc as f32,
                d: kd as f32,
                e: ke as f32,
                f: kf as f32,
            },
        ]))
    }
}

pub fn transform_matrix(list: &crate::values::TransformList, w: f32, h: f32) -> kurbo::Affine {
    let mut m = kurbo::Affine::IDENTITY;
    for f in &list.0 {
        use crate::values::TransformFn::*;
        let t = match f {
            Translate { x, y } => {
                kurbo::Affine::translate((x.resolve(w) as f64, y.resolve(h) as f64))
            }
            TranslateX(x) => kurbo::Affine::translate((x.resolve(w) as f64, 0.0)),
            TranslateY(y) => kurbo::Affine::translate((0.0, y.resolve(h) as f64)),
            Scale { x, y } => kurbo::Affine::scale_non_uniform(*x as f64, *y as f64),
            Rotate(r) => kurbo::Affine::rotate(*r as f64),
            Skew { x, y } => kurbo::Affine::skew(*x as f64, *y as f64),
            Matrix { a, b, c, d, e, f } => kurbo::Affine::new([
                *a as f64, *b as f64, *c as f64, *d as f64, *e as f64, *f as f64,
            ]),
        };
        m = m * t;
    }
    m
}

fn lerp_filters(
    a: &[crate::values::FilterFn],
    b: &[crate::values::FilterFn],
    t: f32,
) -> Vec<crate::values::FilterFn> {
    // Pairwise by index; mismatched → discrete jump per spec approximation.
    let n = a.len().max(b.len());
    (0..n)
        .map(|i| match (a.get(i), b.get(i)) {
            (Some(x), Some(y)) => {
                use crate::values::FilterFn as F;
                match (x, y) {
                    (F::Blur(x), F::Blur(y)) => F::Blur(lerp_f32(*x, *y, t)),
                    (F::Opacity(x), F::Opacity(y)) => F::Opacity(lerp_f32(*x, *y, t)),
                    (F::Brightness(x), F::Brightness(y)) => F::Brightness(lerp_f32(*x, *y, t)),
                    (F::Contrast(x), F::Contrast(y)) => F::Contrast(lerp_f32(*x, *y, t)),
                    (F::Saturate(x), F::Saturate(y)) => F::Saturate(lerp_f32(*x, *y, t)),
                    (F::Grayscale(x), F::Grayscale(y)) => F::Grayscale(lerp_f32(*x, *y, t)),
                    (F::Sepia(x), F::Sepia(y)) => F::Sepia(lerp_f32(*x, *y, t)),
                    (F::Invert(x), F::Invert(y)) => F::Invert(lerp_f32(*x, *y, t)),
                    (F::HueRotate(x), F::HueRotate(y)) => F::HueRotate(lerp_f32(*x, *y, t)),
                    _ => {
                        if t < 0.5 {
                            *x
                        } else {
                            *y
                        }
                    }
                }
            }
            (Some(x), None) | (None, Some(x)) => *x,
            (None, None) => crate::values::FilterFn::Opacity(1.0),
        })
        .collect()
}

/// The animation/transition timeline for a document.
#[derive(Default)]
pub struct AnimationTimeline {
    pub transitions: Vec<(crate::dom::NodeId, RunningTransition)>,
    pub anims: Vec<(crate::dom::NodeId, RunningAnim)>,
}

#[derive(Debug, Clone)]
pub struct RunningAnim {
    pub spec: AnimationSpec,
    pub keyframes: crate::css::KeyframesRule,
    pub start_time: f64,
    pub duration: f32, // seconds for ONE iteration
    /// Frozen evaluation time while `animation-play-state: paused`.
    pub paused_at: Option<f64>,
}

impl AnimationTimeline {
    /// Called by the engine after cascade: compare before/after styles and
    /// spawn/retarget transitions (spec before-change/after-change behavior).
    pub fn sync_transitions(
        &mut self,
        node: crate::dom::NodeId,
        before: Option<&ComputedStyle>,
        after: &ComputedStyle,
        now: f64,
    ) -> bool {
        let before = match before {
            Some(b) => b,
            None => return false,
        };
        let mut changed = false;
        // Candidate properties = union of animatable props present in either.
        let props = [
            PropertyId::Opacity,
            PropertyId::Transform,
            PropertyId::BackgroundColor,
            PropertyId::Color,
            PropertyId::Width,
            PropertyId::Height,
            PropertyId::BorderRadius,
            PropertyId::BoxShadow,
            PropertyId::MarginTop,
            PropertyId::MarginRight,
            PropertyId::MarginBottom,
            PropertyId::MarginLeft,
            PropertyId::PaddingTop,
            PropertyId::PaddingRight,
            PropertyId::PaddingBottom,
            PropertyId::PaddingLeft,
            PropertyId::FontSize,
            PropertyId::FontWeight,
            PropertyId::LetterSpacing,
            PropertyId::Top,
            PropertyId::Right,
            PropertyId::Bottom,
            PropertyId::Left,
            PropertyId::Filter,
            PropertyId::TextShadow,
            PropertyId::FlexGrow,
            PropertyId::FlexShrink,
            PropertyId::RowGap,
            PropertyId::ColumnGap,
        ];
        for prop in props {
            let a = extract_prop(before, &prop);
            let b = extract_prop(after, &prop);
            if a == b {
                continue;
            }
            if matches!(a, PropValue::Discrete) || matches!(b, PropValue::Discrete) {
                // Only animate discrete values if explicitly listed; v0.1 skips.
                continue;
            }
            let (duration, easing, delay) = match after.transition.for_prop(prop.name()) {
                Some(v) if v.0 > 0.0 => v,
                _ => continue,
            };
            // Retarget: if a transition on (node, prop) is running, start from
            // its CURRENT animated value (css-transitions §4).
            let from = self.current_value(node, &prop, now).unwrap_or(a);
            self.transitions
                .retain(|(n, t)| !(n == &node && &t.prop == &prop));
            self.transitions.push((
                node,
                RunningTransition {
                    prop,
                    start_time: now,
                    delay,
                    duration,
                    easing,
                    from,
                    to: b,
                },
            ));
            changed = true;
        }
        changed
    }

    /// Current animated value of a prop (transition or keyframe anims).
    fn current_value(
        &self,
        node: crate::dom::NodeId,
        prop: &PropertyId,
        now: f64,
    ) -> Option<PropValue> {
        for (n, t) in &self.transitions {
            if n == &node && &t.prop == prop {
                return Some(self.transition_value(t, now));
            }
        }
        for (n, a) in &self.anims {
            if n == &node {
                if let Some(v) = self.anim_value(a, prop, now, None) {
                    return Some(v);
                }
            }
        }
        None
    }

    pub fn transition_value(&self, t: &RunningTransition, now: f64) -> PropValue {
        let elapsed = (now - t.start_time) as f32 - t.delay;
        if elapsed <= 0.0 {
            return t.from.clone();
        }
        let p = (elapsed / t.duration.max(0.0001)).clamp(0.0, 1.0);
        let e = t.easing.evaluate(p);
        // basis for % resolution: rough (viewport-ish 1.0); % values interpolate
        // in % space when both %, else px — matches lerp_props behavior.
        lerp_props(&t.from, &t.to, e, 0.0)
    }

    /// Evaluate keyframe animations: returns per-node property overrides.
    /// `underlying` is the un-animated computed style, used to synthesize
    /// missing keyframes per css-animations §4.5.1.
    pub fn anim_value(
        &self,
        a: &RunningAnim,
        prop: &PropertyId,
        now: f64,
        underlying: Option<&ComputedStyle>,
    ) -> Option<PropValue> {
        // Paused animations freeze at the pause instant.
        let eval_now = match a.spec.play_state {
            crate::decl::AnimPlayState::Paused => a.paused_at.unwrap_or(now),
            crate::decl::AnimPlayState::Running => now,
        };
        let elapsed = (eval_now - a.start_time) as f32 - a.spec.delay;
        if elapsed < 0.0 {
            // Before delay: fill backwards if requested.
            if matches!(a.spec.fill, AnimFill::Backwards | AnimFill::Both) {
                return self.eval_frames(prop, a.keyframes.frames.first()?, underlying);
            }
            return None;
        }
        let total = a.duration.max(0.0001);
        let raw = elapsed / total;
        let iter = a.spec.iteration;
        let finished = if matches!(iter, x if x == ANIM_INFINITE) {
            false
        } else {
            raw >= iter
        };
        let progress = if matches!(iter, x if x == ANIM_INFINITE) {
            raw
        } else {
            raw.min(iter.max(0.0))
        };
        if finished && matches!(a.spec.fill, AnimFill::None) {
            return None;
        }
        // Current iteration + local progress with direction applied.
        let it = progress.floor() as u64;
        let mut local = progress.fract();
        if finished && local == 0.0 && progress > 0.0 {
            local = 1.0;
        }
        let reverse = match a.spec.direction {
            AnimDirection::Normal => false,
            AnimDirection::Reverse => true,
            AnimDirection::Alternate => it % 2 == 1,
            AnimDirection::AlternateReverse => it % 2 == 0,
        };
        let _ = reverse;
        // Find surrounding frames.
        let frames = &a.keyframes.frames;
        if frames.is_empty() {
            return None;
        }
        let (f0, f1) = surrounding_frames(frames, local, reverse);
        let span = (f1.offset - f0.offset).max(0.000001);
        let seg = ((local - f0.offset) / span).clamp(0.0, 1.0);
        let easing = f1
            .easing
            .clone()
            .or_else(|| Some(a.spec.easing.clone()))
            .unwrap_or(Easing::Ease);
        let e = easing.evaluate(seg);
        // Missing-keyframe synthesis: absent keyframe sides fall back to the
        // underlying computed value (css-animations §4.5.1).
        let to = f1
            .decls
            .iter()
            .find(|d| d.prop == *prop)
            .and_then(|d| decl_to_prop(&d.raw, &d.prop))
            .or_else(|| underlying.map(|u| extract_prop(u, prop)));
        let from = f0
            .decls
            .iter()
            .find(|d| d.prop == *prop)
            .and_then(|d| decl_to_prop(&d.raw, &d.prop))
            .or_else(|| underlying.map(|u| extract_prop(u, prop)));
        match (from, to) {
            (Some(f), Some(t)) => Some(lerp_props(&f, &t, e, 0.0)),
            (None, Some(t)) => Some(t),
            _ => None,
        }
    }

    fn eval_frames(
        &self,
        prop: &PropertyId,
        frame: &crate::css::Keyframe,
        underlying: Option<&ComputedStyle>,
    ) -> Option<PropValue> {
        for d in &frame.decls {
            if d.prop == *prop {
                return decl_to_prop(&d.raw, &d.prop);
            }
        }
        underlying.map(|u| extract_prop(u, prop))
    }

    /// Whether the keyframe animation still **drives repaints** at `now`.
    ///
    /// Finished animations stay in the timeline (their fill-mode end value
    /// keeps applying through `effective_styles`, and a fresh cascade must
    /// not restart them), but they no longer count as work to do: a document
    /// whose animations have all finished is static and the embedder can stop
    /// ticking and painting. Paused animations are frozen frames too — they
    /// only resume through a style change, which arrives as an event.
    pub(crate) fn anim_in_flight(a: &RunningAnim, now: f64) -> bool {
        if matches!(a.spec.play_state, crate::decl::AnimPlayState::Paused) {
            return false;
        }
        let elapsed = (now - a.start_time) as f32 - a.spec.delay;
        if elapsed < 0.0 {
            // In the delay window the value is constant (backwards fill or
            // nothing) — already painted by the cascade that started it.
            return false;
        }
        if a.spec.iteration == ANIM_INFINITE {
            return true;
        }
        elapsed < a.duration.max(0.0001) * a.spec.iteration.max(0.0)
    }

    /// Advance to `now`: returns true if anything still needs repaints.
    ///
    /// Transitions are dropped once complete. Keyframe animations are
    /// *retained* after finishing (fill-mode end values keep applying and a
    /// re-cascade must not restart them) but no longer count as animating.
    pub fn tick(&mut self, now: f64) -> bool {
        self.transitions
            .retain(|(_, t)| (now - t.start_time) as f32 - t.delay < t.duration);
        !self.transitions.is_empty() || self.anims.iter().any(|(_, a)| Self::anim_in_flight(a, now))
    }

    /// Whether a layout-affecting (non-compositor) animation or transition
    /// FINISHED within `(prev_now, now]`: its end instant lies in the interval
    /// that this tick just jumped over. When an embedder's frames are sparse
    /// (blocking event loops, tests), a finished width/height animation would
    /// otherwise never trigger its final relayout — `tick` reports "not
    /// animating" and the layout keeps the animation's first-frame geometry
    /// forever (the demo progress bar froze at its 4% from-frame).
    pub fn finished_layout_anim_between(&self, prev_now: f64, now: f64) -> bool {
        fn is_compositor(prop: &PropertyId) -> bool {
            matches!(
                prop,
                PropertyId::Transform
                    | PropertyId::Translate
                    | PropertyId::Rotate
                    | PropertyId::Scale
                    | PropertyId::Opacity
            )
        }
        fn keyframes_are_compositor(kf: &crate::css::KeyframesRule) -> bool {
            kf.frames
                .iter()
                .all(|f| f.decls.iter().all(|d| is_compositor(&d.prop)))
        }
        if now <= prev_now {
            return false;
        }
        let anim_finished_in = |a: &RunningAnim| {
            let end = a.start_time + a.spec.delay as f64 + a.duration.max(0.0) as f64;
            end > prev_now && end <= now
        };
        let trans_finished_in = |t: &RunningTransition| {
            let end = t.start_time + t.delay as f64 + t.duration as f64;
            end > prev_now && end <= now
        };
        self.anims
            .iter()
            .any(|(_, a)| anim_finished_in(a) && !keyframes_are_compositor(&a.keyframes))
            || self
                .transitions
                .iter()
                .any(|(_, t)| trans_finished_in(t) && !is_compositor(&t.prop))
    }

    /// Earliest point in the future at which the timeline needs a tick
    /// (a delayed animation starts, or a finished animation would be
    /// relevant again). `None` means the timeline has nothing pending — the
    /// embedder can block on input events. In-flight animations are not
    /// considered (their caller pumps at frame rate while they run).
    pub fn next_wake(&self, now: f64) -> Option<f64> {
        let mut wake: Option<f64> = None;
        let mut consider = |t: f64| {
            if t > now {
                wake = Some(match wake {
                    Some(w) => w.min(t),
                    None => t,
                });
            }
        };
        for (_, t) in &self.transitions {
            consider(t.start_time + t.delay as f64 + t.duration as f64);
        }
        for (_, a) in &self.anims {
            if Self::anim_in_flight(a, now) {
                continue;
            }
            if matches!(a.spec.play_state, crate::decl::AnimPlayState::Paused) {
                continue;
            }
            let start = a.start_time + a.spec.delay as f64;
            if now < start {
                consider(start);
                continue;
            }
            if a.spec.iteration != ANIM_INFINITE {
                consider(start + (a.duration.max(0.0001) * a.spec.iteration.max(0.0)) as f64);
            }
        }
        wake
    }

    pub fn is_animating(&self, node: crate::dom::NodeId) -> bool {
        self.transitions.iter().any(|(n, _)| n == &node)
            || self.anims.iter().any(|(n, _)| n == &node)
    }

    /// Whether every running animation targets compositor-only properties
    /// (transform/translate/rotate/scale/opacity). Those are applied at paint
    /// time without relayout — the engine skips layout for them.
    pub fn compositor_only(&self) -> bool {
        const COMPOSITOR_PROPS: &[PropertyId] = &[
            PropertyId::Transform,
            PropertyId::Translate,
            PropertyId::Rotate,
            PropertyId::Scale,
            PropertyId::Opacity,
        ];
        self.transitions
            .iter()
            .all(|(_, t)| COMPOSITOR_PROPS.contains(&t.prop))
            && self.anims.iter().all(|(_, a)| {
                a.keyframes
                    .frames
                    .iter()
                    .all(|f| f.decls.iter().all(|d| COMPOSITOR_PROPS.contains(&d.prop)))
            })
    }

    pub fn drop_transitions_for(&mut self, node: crate::dom::NodeId) {
        self.transitions.retain(|(n, _)| *n != node);
    }
}

fn surrounding_frames<'a>(
    frames: &'a [crate::css::Keyframe],
    p: f32,
    reverse: bool,
) -> (&'a crate::css::Keyframe, &'a crate::css::Keyframe) {
    let mut f0 = frames.first().unwrap();
    let mut f1 = frames.last().unwrap();
    let pos = if reverse { 1.0 - p } else { p };
    for w in frames.windows(2) {
        if pos >= w[0].offset && pos <= w[1].offset {
            f0 = &w[0];
            f1 = &w[1];
            break;
        }
    }
    if pos <= frames.first().unwrap().offset {
        f0 = frames.first().unwrap();
        f1 = frames.first().unwrap();
    }
    if pos >= frames.last().unwrap().offset {
        f0 = frames.last().unwrap();
        f1 = frames.last().unwrap();
    }
    (f0, f1)
}

fn decl_to_prop(raw: &str, prop: &PropertyId) -> Option<PropValue> {
    let env = ValueEnv::default();
    let parsed = crate::decl::parse_declaration(prop, raw, &env)?;
    use PropertyId::*;
    Some(match (prop, &parsed) {
        (Opacity, ParsedValue::Num(n)) => PropValue::Num(*n),
        (FontSize, ParsedValue::Length(Length::Px(v))) => PropValue::Num(*v),
        (Width, ParsedValue::Length(l))
        | (Height, ParsedValue::Length(l))
        | (MarginTop, ParsedValue::Length(l))
        | (MarginLeft, ParsedValue::Length(l))
        | (MarginRight, ParsedValue::Length(l))
        | (MarginBottom, ParsedValue::Length(l))
        | (Top, ParsedValue::Length(l))
        | (Left, ParsedValue::Length(l))
        | (Right, ParsedValue::Length(l))
        | (Bottom, ParsedValue::Length(l))
        | (RowGap, ParsedValue::Length(l))
        | (ColumnGap, ParsedValue::Length(l)) => PropValue::Length(*l),
        (PaddingTop, ParsedValue::LenPct(l))
        | (PaddingLeft, ParsedValue::LenPct(l))
        | (PaddingRight, ParsedValue::LenPct(l))
        | (PaddingBottom, ParsedValue::LenPct(l)) => PropValue::LenPct(*l),
        (BorderRadius, ParsedValue::RadiusSides(r)) => PropValue::LenPct(r[0]),
        (Color, ParsedValue::Color(c)) => PropValue::Color(*c),
        (BackgroundColor, ParsedValue::Color(c)) => PropValue::Color(*c),
        (BoxShadow, ParsedValue::Shadows(s)) => PropValue::Shadows(s.clone()),
        (TextShadow, ParsedValue::Shadows(s)) => PropValue::Shadows(s.clone()),
        (Transform, ParsedValue::Transform(t)) => PropValue::Transform(t.clone()),
        (Translate, ParsedValue::Transform(t)) => PropValue::Transform(t.clone()),
        (Rotate, ParsedValue::Transform(t)) => PropValue::Transform(t.clone()),
        (Scale, ParsedValue::Transform(t)) => PropValue::Transform(t.clone()),
        (FontWeight, ParsedValue::Num(n)) => PropValue::Num(*n),
        (LetterSpacing, ParsedValue::Num(n)) => PropValue::Num(*n),
        (LineHeight, ParsedValue::LineHeight(l)) => PropValue::LineHeight(*l),
        (Filter, ParsedValue::Filters(f)) => PropValue::FilterList(f.clone()),
        (ZIndex, ParsedValue::ZIndex(z)) => PropValue::Num(*z as f32),
        _ => PropValue::Discrete,
    })
}

/// Build running keyframe animations from a computed style + parsed @keyframes.
pub fn start_animations(
    timeline: &mut AnimationTimeline,
    node: crate::dom::NodeId,
    style: &ComputedStyle,
    keyframes: &HashMap<String, crate::css::KeyframesRule>,
    now: f64,
    reduced_motion: bool,
) {
    if reduced_motion {
        return; // honor prefers-reduced-motion: don't run entrance animations
    }
    for spec in &style.animations {
        if let Some(kf) = keyframes.get(&spec.name) {
            let duration = spec.duration;
            if duration <= 0.0 {
                continue;
            }
            // Already running with the same name: keep its clock (do not restart
            // on every cascade pass).
            if timeline
                .anims
                .iter()
                .any(|(n, a)| n == &node && a.spec.name == spec.name)
            {
                continue;
            }
            timeline.anims.push((
                node,
                RunningAnim {
                    spec: spec.clone(),
                    keyframes: kf.clone(),
                    start_time: now,
                    duration,
                    paused_at: None,
                },
            ));
        }
    }
}
