//! Sunburst geometry shared by drawing and hit testing: which arcs are shown,
//! and how the zoom/pan viewport maps screen points into chart space.
//!
//! # Chart space and screen space
//!
//! *Chart space* is the unzoomed picture: origin at the chart centre, the
//! outermost ring at `fit_radius` (the circle fitted into the available
//! area), y pointing down. *Screen space* is chart space seen through a
//! [`Viewport`]: `screen = chart * scale + (tx, ty)`, again relative to the
//! centre of the view. A front end draws with that one transform and
//! hit-tests with its inverse, so what is drawn is what is hit.
//!
//! # Tiny arcs
//!
//! A very tiny or zero-byte item has an arc too small to see or to point at.
//! [`visible_layout`] omits such arcs (and the arcs of anything inside them)
//! when their length at the arc's mid-radius, at the default fit scale, is
//! below [`MIN_ARC_PX`]. This is a screen-space threshold, not a byte cutoff.
//! It is measured at the *fit* scale and never at the zoomed scale, so the
//! set of visible arcs does not change while pinching. Omitted items remain
//! in the ranked list, in the totals, and in the angle arithmetic: the
//! remaining arcs keep their true shares and there is no "smaller items"
//! bucket. Omitted arcs also have no hit target.

use crate::chart::{NodePath, SunburstSegment, ring_width};

/// Shortest arc, in points at the default fit scale, that is still drawn and
/// hit-testable. About one stroke plus a gap: shorter arcs are slivers that
/// cannot be seen or pointed at.
pub const MIN_ARC_PX: f64 = 2.0;

/// Zoom limits. 1.0 is the fitted chart.
pub const MIN_SCALE: f64 = 1.0;
pub const MAX_SCALE: f64 = 24.0;

/// The arcs that are shown, with the ring width they are drawn at.
#[derive(Clone, Debug, PartialEq)]
pub struct VisibleLayout {
    pub segments: Vec<SunburstSegment>,
    /// Deepest ring among the shown segments.
    pub max_depth: u32,
    /// Ring width in chart space, from the shown segments' depth.
    pub ring_w: f64,
    pub fit_radius: f64,
}

/// Filters the preorder segments from `ChartModel::sunburst_segments` in
/// place for a chart fitted to `fit_radius`.
///
/// The threshold uses the ring width of the *unfiltered* depth, so the set of
/// shown arcs depends only on the tree and the fit radius. The drawn ring
/// width is then derived from the deepest shown ring, which is never
/// narrower, so a shown arc is never shorter than the threshold.
pub fn visible_layout(mut segments: Vec<SunburstSegment>, fit_radius: f64) -> VisibleLayout {
    let full_depth = segments.iter().map(|s| s.depth).max().unwrap_or(0);
    let test_ring = f64::from(ring_width(fit_radius as f32, full_depth));
    let mut omitted_depth = None;
    segments.retain(|seg| {
        if omitted_depth.is_some_and(|depth| seg.depth > depth) {
            return false;
        }
        omitted_depth = None;
        let mid_radius = (f64::from(seg.depth) + 0.5) * test_ring;
        let arc_px = (seg.end - seg.start) * std::f64::consts::TAU * mid_radius;
        if seg.depth > 0 && arc_px < MIN_ARC_PX {
            omitted_depth = Some(seg.depth);
            return false;
        }
        true
    });
    segments.shrink_to_fit();
    let max_depth = segments.iter().map(|s| s.depth).max().unwrap_or(0);
    VisibleLayout {
        ring_w: f64::from(ring_width(fit_radius as f32, max_depth)),
        segments,
        max_depth,
        fit_radius,
    }
}

impl VisibleLayout {
    /// The shown segment at chart-space polar position `(r, turns)`, where
    /// `turns` is clockwise from 12 o'clock in `[0, 1)`. Omitted arcs and
    /// anything outside the outer ring is a miss.
    pub fn hit_chart(&self, r: f64, turns: f64) -> Option<&SunburstSegment> {
        if r < 0.0 || self.ring_w <= 0.0 {
            return None;
        }
        let depth = (r / self.ring_w).floor() as u32;
        if depth > self.max_depth {
            return None;
        }
        self.segments
            .iter()
            .filter(|s| s.depth == depth)
            .find(|s| turns >= s.start && turns < s.end)
    }
}

/// Zoom and pan of the chart, in screen points relative to the view centre.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    scale: f64,
    tx: f64,
    ty: f64,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            scale: 1.0,
            tx: 0.0,
            ty: 0.0,
        }
    }
}

impl Viewport {
    pub fn scale(&self) -> f64 {
        self.scale
    }

    pub fn offset(&self) -> (f64, f64) {
        (self.tx, self.ty)
    }

    pub fn is_zoomed(&self) -> bool {
        self.scale > MIN_SCALE + 1e-9
    }

    /// Back to the fitted chart.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Multiplies the zoom by `factor`, keeping the chart point under
    /// `(px, py)` (screen, relative to the view centre) under the pointer.
    /// The scale is clamped to `[MIN_SCALE, MAX_SCALE]`.
    pub fn zoom_about(&mut self, px: f64, py: f64, factor: f64, fit_radius: f64) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let next = (self.scale * factor).clamp(MIN_SCALE, MAX_SCALE);
        let applied = next / self.scale;
        self.tx = px - (px - self.tx) * applied;
        self.ty = py - (py - self.ty) * applied;
        self.scale = next;
        self.clamp(fit_radius);
    }

    /// Pans by a screen-space delta. Without zoom there is nothing to pan.
    pub fn pan(&mut self, dx: f64, dy: f64, fit_radius: f64) {
        self.tx += dx;
        self.ty += dy;
        self.clamp(fit_radius);
    }

    /// Keeps the zoomed chart covering the fitted area, so it cannot be
    /// dragged away or left off-screen.
    fn clamp(&mut self, fit_radius: f64) {
        let limit = (self.scale - 1.0) * fit_radius.max(0.0);
        self.tx = self.tx.clamp(-limit, limit);
        self.ty = self.ty.clamp(-limit, limit);
    }

    /// Chart space → screen space (relative to the view centre).
    pub fn to_screen(&self, x: f64, y: f64) -> (f64, f64) {
        (x * self.scale + self.tx, y * self.scale + self.ty)
    }

    /// Screen space (relative to the view centre) → chart space.
    pub fn to_chart(&self, x: f64, y: f64) -> (f64, f64) {
        ((x - self.tx) / self.scale, (y - self.ty) / self.scale)
    }
}

/// Polar form of a chart-space point: radius and clockwise turns from
/// 12 o'clock in `[0, 1)`.
pub fn polar(x: f64, y: f64) -> (f64, f64) {
    let r = x.hypot(y);
    let mut turns = (y.atan2(x) + std::f64::consts::FRAC_PI_2) / std::f64::consts::TAU;
    turns -= turns.floor();
    (r, turns)
}

/// Hit test of a screen point (relative to the view centre) through the
/// viewport and the shown layout. This is the only hit-test front ends use.
pub fn hit_screen(
    layout: &VisibleLayout,
    viewport: &Viewport,
    sx: f64,
    sy: f64,
) -> Option<NodePath> {
    let (cx, cy) = viewport.to_chart(sx, sy);
    let (r, turns) = polar(cx, cy);
    layout.hit_chart(r, turns).map(|s| s.path.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(depth: u32, path: &[usize], start: f64, end: f64) -> SunburstSegment {
        SunburstSegment {
            start,
            end,
            depth,
            path: path.to_vec(),
            name: String::new(),
            size: 0,
            incomplete: false,
            is_directory: false,
        }
    }

    /// Centre, two big arcs, one zero-width arc, one tiny arc with a child.
    fn sample() -> Vec<SunburstSegment> {
        vec![
            seg(0, &[], 0.0, 1.0),
            seg(1, &[0], 0.0, 0.6),
            seg(1, &[1], 0.6, 0.999),
            seg(1, &[2], 0.999, 0.9995), // tiny
            seg(2, &[2, 0], 0.999, 0.9995),
            seg(1, &[3], 0.9995, 0.9995), // zero bytes
        ]
    }

    fn paths(l: &VisibleLayout) -> Vec<Vec<usize>> {
        l.segments.iter().map(|s| s.path.clone()).collect()
    }

    #[test]
    fn tiny_and_zero_arcs_and_their_children_are_omitted() {
        let l = visible_layout(sample(), 200.0);
        assert_eq!(paths(&l), vec![vec![], vec![0], vec![1]]);
    }

    #[test]
    fn shown_arcs_keep_their_true_angles() {
        let all = sample();
        let l = visible_layout(all.clone(), 200.0);
        for shown in &l.segments {
            let original = all.iter().find(|s| s.path == shown.path).unwrap();
            assert_eq!((shown.start, shown.end), (original.start, original.end));
        }
        // The omitted sliver leaves a gap; shares were not re-normalised.
        assert!(l.segments[2].end < 1.0);
    }

    #[test]
    fn threshold_is_screen_space_not_bytes() {
        // The same span survives in a bigger chart.
        let all = vec![seg(0, &[], 0.0, 1.0), seg(1, &[0], 0.0, 0.003)];
        assert_eq!(visible_layout(all.clone(), 100.0).segments.len(), 1);
        assert_eq!(visible_layout(all, 400.0).segments.len(), 2);
    }

    #[test]
    fn shown_arcs_are_never_shorter_than_the_threshold() {
        let l = visible_layout(sample(), 200.0);
        for s in l.segments.iter().filter(|s| s.depth > 0) {
            let arc =
                (s.end - s.start) * std::f64::consts::TAU * (f64::from(s.depth) + 0.5) * l.ring_w;
            assert!(arc >= MIN_ARC_PX, "{:?} is {arc}px", s.path);
        }
    }

    #[test]
    fn visibility_does_not_depend_on_zoom() {
        let all = sample();
        let before = visible_layout(all.clone(), 200.0);
        let mut vp = Viewport::default();
        vp.zoom_about(30.0, -20.0, 8.0, 200.0);
        // The layout takes no viewport at all; it is identical afterwards.
        assert_eq!(before, visible_layout(all, 200.0));
    }

    #[test]
    fn omitted_arcs_have_no_hit_target() {
        let l = visible_layout(sample(), 200.0);
        let vp = Viewport::default();
        // Angle 0.99975 (the sliver) at ring 1.
        let r = 1.5 * l.ring_w;
        let a = 0.99975 * std::f64::consts::TAU - std::f64::consts::FRAC_PI_2;
        assert_eq!(hit_screen(&l, &vp, r * a.cos(), r * a.sin()), None);
        // The big arc beside it is still hit.
        let a = 0.3 * std::f64::consts::TAU - std::f64::consts::FRAC_PI_2;
        assert_eq!(hit_screen(&l, &vp, r * a.cos(), r * a.sin()), Some(vec![0]));
    }

    #[test]
    fn centre_and_outside() {
        let l = visible_layout(sample(), 200.0);
        let vp = Viewport::default();
        assert_eq!(hit_screen(&l, &vp, 0.0, 0.0), Some(vec![]));
        assert_eq!(
            hit_screen(&l, &vp, 199.0, 0.0),
            None,
            "beyond the outer ring"
        );
    }

    #[test]
    fn zoom_keeps_the_point_under_the_pointer() {
        let mut vp = Viewport::default();
        let (px, py) = (50.0, -30.0);
        let chart_before = vp.to_chart(px, py);
        vp.zoom_about(px, py, 4.0, 200.0);
        let chart_after = vp.to_chart(px, py);
        assert!((chart_before.0 - chart_after.0).abs() < 1e-9);
        assert!((chart_before.1 - chart_after.1).abs() < 1e-9);
        assert!((vp.scale() - 4.0).abs() < 1e-12);
    }

    #[test]
    fn scale_is_clamped_and_reset_restores_the_fit() {
        let mut vp = Viewport::default();
        vp.zoom_about(0.0, 0.0, 0.1, 200.0);
        assert_eq!(vp.scale(), MIN_SCALE, "cannot zoom out past the fit");
        vp.zoom_about(0.0, 0.0, 1e6, 200.0);
        assert_eq!(vp.scale(), MAX_SCALE);
        vp.zoom_about(0.0, 0.0, f64::NAN, 200.0);
        assert_eq!(vp.scale(), MAX_SCALE, "a bad factor is ignored");
        vp.reset();
        assert_eq!(vp, Viewport::default());
        assert!(!vp.is_zoomed());
    }

    #[test]
    fn pan_is_limited_and_does_nothing_unzoomed() {
        let mut vp = Viewport::default();
        vp.pan(100.0, 100.0, 200.0);
        assert_eq!(vp.offset(), (0.0, 0.0));
        vp.zoom_about(0.0, 0.0, 2.0, 200.0);
        vp.pan(1e6, -1e6, 200.0);
        assert_eq!(vp.offset(), (200.0, -200.0));
    }

    #[test]
    fn what_is_drawn_is_what_is_hit_at_any_zoom_and_pan() {
        let all = sample();
        let l = visible_layout(all, 200.0);
        for (zx, zy, factor, dx, dy) in [
            (0.0, 0.0, 1.0, 0.0, 0.0),
            (40.0, 10.0, 3.0, 0.0, 0.0),
            (-70.0, 90.0, 6.5, 25.0, -40.0),
            (10.0, 10.0, 24.0, -300.0, 300.0),
        ] {
            let mut vp = Viewport::default();
            vp.zoom_about(zx, zy, factor, l.fit_radius);
            vp.pan(dx, dy, l.fit_radius);
            for s in l.segments.iter().filter(|s| s.depth > 0) {
                // Draw position of the arc's mid-point...
                let turns = (s.start + s.end) / 2.0;
                let r = (f64::from(s.depth) + 0.5) * l.ring_w;
                let a = turns * std::f64::consts::TAU - std::f64::consts::FRAC_PI_2;
                let (sx, sy) = vp.to_screen(r * a.cos(), r * a.sin());
                // ...is hit at that screen position.
                assert_eq!(
                    hit_screen(&l, &vp, sx, sy),
                    Some(s.path.clone()),
                    "zoom {factor} pan ({dx},{dy})"
                );
            }
        }
    }

    #[test]
    fn polar_matches_the_turn_convention() {
        let close = |a: f64, b: f64| (a - b).abs() < 1e-12;
        assert!(close(polar(0.0, -1.0).1, 0.0), "12 o'clock");
        assert!(close(polar(1.0, 0.0).1, 0.25), "3 o'clock");
        assert!(close(polar(0.0, 1.0).1, 0.5), "6 o'clock");
        assert!(close(polar(-1.0, 0.0).1, 0.75), "9 o'clock");
    }
}
