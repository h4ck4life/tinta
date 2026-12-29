//! Pure zoom/pan state for the native image viewer.
//!
//! The viewer keeps a natural-pixel zoom scale (1.0 = 100%) or a fit mode that recomputes as the
//! pane resizes. Offsets are measured in points from the image's centred position inside the
//! viewport so hit math and layout stay independent from the webview element tree.

/// Minimum manual zoom, as a fraction of the image's natural size.
pub const MIN_ZOOM: f32 = 0.1;
/// Maximum manual zoom, as a fraction of the image's natural size.
pub const MAX_ZOOM: f32 = 16.0;
/// Multiplicative step for keyboard zoom in/out.
pub const ZOOM_STEP: f32 = std::f32::consts::SQRT_2;
/// Fit-only padding around the image, in points on each side.
pub const FIT_PADDING: f32 = 16.0;

fn finite_positive(v: f32) -> Option<f32> {
    (v.is_finite() && v > 0.0).then_some(v)
}

fn sanitize_size(size: [f32; 2]) -> [f32; 2] {
    [
        finite_positive(size[0]).unwrap_or(1.0),
        finite_positive(size[1]).unwrap_or(1.0),
    ]
}

fn sanitize_viewport(viewport: [f32; 2]) -> [f32; 2] {
    [
        if viewport[0].is_finite() && viewport[0] > 0.0 { viewport[0] } else { 0.0 },
        if viewport[1].is_finite() && viewport[1] > 0.0 { viewport[1] } else { 0.0 },
    ]
}

/// Scale that fits `natural` inside `viewport` with `padding`, never upscaling past 100%.
pub fn fit_scale(natural: [f32; 2], viewport: [f32; 2], padding: f32) -> f32 {
    let natural = sanitize_size(natural);
    let viewport = sanitize_viewport(viewport);
    if viewport[0] <= 0.0 || viewport[1] <= 0.0 {
        return 1.0;
    }
    let pad = if padding.is_finite() { padding.max(0.0) } else { 0.0 };
    let avail_w = (viewport[0] - 2.0 * pad).max(1.0);
    let avail_h = (viewport[1] - 2.0 * pad).max(1.0);
    (avail_w / natural[0])
        .min(avail_h / natural[1])
        .min(1.0)
        .clamp(MIN_ZOOM, MAX_ZOOM)
}

/// One image tab's zoom mode and pan offset.
#[derive(Debug, Default)]
pub struct ImageViewState {
    /// `None` means fit-to-pane; `Some(scale)` is a natural scale clamped to `MIN..MAX`.
    pub manual_zoom: Option<f32>,
    /// Offset of the image centre from the viewport centre, in points.
    pub pan: [f32; 2],
    /// Pan offset captured at the start of a drag gesture.
    pub(crate) drag_from: Option<[f32; 2]>,
    /// True while a drag pan gesture is active.
    pub(crate) dragging: bool,
}

/// The resolved placement of an image inside its viewport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedImage {
    pub scale: f32,
    pub fit: f32,
    pub pan: [f32; 2],
    /// Scaled image size in points.
    pub size: [f32; 2],
    /// Top-left of the image relative to the viewport, in points.
    pub origin: [f32; 2],
    pub zoomed: bool,
}

impl ImageViewState {
    /// Resolves the current mode against the image's natural size and the pane viewport.
    pub fn resolve(&self, natural: [f32; 2], viewport: [f32; 2], padding: f32) -> ResolvedImage {
        let natural = sanitize_size(natural);
        let viewport = sanitize_viewport(viewport);
        let fit = fit_scale(natural, viewport, padding);
        let scale = self
            .manual_zoom
            .filter(|v| v.is_finite())
            .unwrap_or(fit)
            .clamp(MIN_ZOOM, MAX_ZOOM);
        let size = [natural[0] * scale, natural[1] * scale];
        let mut pan = [
            if self.pan[0].is_finite() { self.pan[0] } else { 0.0 },
            if self.pan[1].is_finite() { self.pan[1] } else { 0.0 },
        ];
        if viewport[0] > 0.0 && viewport[1] > 0.0 {
            let limit_x = ((size[0] - viewport[0]) * 0.5).max(0.0);
            let limit_y = ((size[1] - viewport[1]) * 0.5).max(0.0);
            pan[0] = pan[0].clamp(-limit_x, limit_x) + 0.0;
            pan[1] = pan[1].clamp(-limit_y, limit_y) + 0.0;
        } else {
            pan = [0.0, 0.0];
        }
        let origin = [
            (viewport[0] - size[0]) * 0.5 + pan[0],
            (viewport[1] - size[1]) * 0.5 + pan[1],
        ];
        ResolvedImage {
            scale,
            fit,
            pan,
            size,
            origin,
            zoomed: scale > fit + 1e-4,
        }
    }

    /// Current natural zoom as a percentage (rounded).
    #[cfg(test)]
    pub fn percent(&self, natural: [f32; 2], viewport: [f32; 2], padding: f32) -> u32 {
        (self.resolve(natural, viewport, padding).scale * 100.0).round().clamp(0.0, 1600.0) as u32
    }

    pub fn is_fit(&self) -> bool {
        self.manual_zoom.is_none()
    }

    /// Snaps back to fit mode. Returns true when the zoom mode or pan changed.
    pub fn fit(&mut self) -> bool {
        let changed = self.manual_zoom.is_some() || self.pan != [0.0, 0.0];
        self.manual_zoom = None;
        self.pan = [0.0, 0.0];
        changed
    }

    /// Sets an explicit natural zoom, anchored at viewport-local `anchor` (centre when `None`).
    pub fn set_zoom(
        &mut self,
        scale: f32,
        anchor: Option<[f32; 2]>,
        natural: [f32; 2],
        viewport: [f32; 2],
        padding: f32,
    ) -> bool {
        if !scale.is_finite() {
            return false;
        }
        let current = self.resolve(natural, viewport, padding);
        let mut next = scale.clamp(MIN_ZOOM, MAX_ZOOM);
        if next >= MAX_ZOOM - 1e-4 {
            next = MAX_ZOOM;
        } else if next <= MIN_ZOOM + 1e-4 {
            next = MIN_ZOOM;
        }
        if (next - current.scale).abs() < 1e-5
            && self.manual_zoom.is_some_and(|v| (v - next).abs() < 1e-5)
        {
            return false;
        }
        let viewport = sanitize_viewport(viewport);
        let anchor_rel = match anchor {
            Some(at) if at[0].is_finite() && at[1].is_finite() => {
                [at[0] - viewport[0] * 0.5, at[1] - viewport[1] * 0.5]
            }
            _ => [0.0, 0.0],
        };
        let ratio = next / current.scale.max(1e-6);
        let pan = [
            anchor_rel[0] - (anchor_rel[0] - current.pan[0]) * ratio,
            anchor_rel[1] - (anchor_rel[1] - current.pan[1]) * ratio,
        ];
        self.manual_zoom = Some(next);
        self.pan = pan;
        let resolved = self.resolve(natural, viewport, padding);
        self.pan = resolved.pan;
        true
    }

    /// Multiplies the current zoom by `factor`, keeping `anchor` pinned.
    pub fn zoom_by(
        &mut self,
        factor: f32,
        anchor: Option<[f32; 2]>,
        natural: [f32; 2],
        viewport: [f32; 2],
        padding: f32,
    ) -> bool {
        if !factor.is_finite() || factor <= 0.0 {
            return false;
        }
        let current = self.resolve(natural, viewport, padding);
        let mut target = (current.scale * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        if target >= MAX_ZOOM - 1e-4 {
            target = MAX_ZOOM;
        } else if target <= MIN_ZOOM + 1e-4 {
            target = MIN_ZOOM;
        }
        if (target - current.scale).abs() < 1e-5 {
            return false;
        }
        self.set_zoom(target, anchor, natural, viewport, padding)
    }

    /// Steps one keyboard zoom step in (`delta > 0`) or out.
    pub fn zoom_step(
        &mut self,
        delta: i32,
        natural: [f32; 2],
        viewport: [f32; 2],
        padding: f32,
    ) -> bool {
        let steps = delta.abs().min(32) as i32;
        if steps == 0 {
            return false;
        }
        let factor = ZOOM_STEP.powi(if delta > 0 { steps } else { -steps });
        self.zoom_by(factor, None, natural, viewport, padding)
    }

    /// Jumps to 100% natural size (clamped to the zoom limits).
    pub fn actual_size(
        &mut self,
        natural: [f32; 2],
        viewport: [f32; 2],
        padding: f32,
    ) -> bool {
        self.set_zoom(1.0, None, natural, viewport, padding)
    }

    /// Pans by a pointer delta in points, clamped to the image bounds.
    pub fn pan_by(
        &mut self,
        delta: [f32; 2],
        natural: [f32; 2],
        viewport: [f32; 2],
        padding: f32,
    ) -> bool {
        if !delta[0].is_finite() || !delta[1].is_finite() {
            return false;
        }
        let current = self.resolve(natural, viewport, padding);
        let target = [current.pan[0] + delta[0], current.pan[1] + delta[1]];
        let old_manual = self.manual_zoom;
        // Panning always leaves fit mode once it actually moves; at fit the image is centred.
        self.manual_zoom = Some(current.scale);
        self.pan = target;
        let resolved = self.resolve(natural, viewport, padding);
        let changed = (resolved.pan[0] - current.pan[0]).abs() > 1e-5
            || (resolved.pan[1] - current.pan[1]).abs() > 1e-5;
        if !changed {
            self.manual_zoom = old_manual;
            self.pan = current.pan;
            return false;
        }
        self.pan = resolved.pan;
        true
    }

    /// Starts a drag pan from the current resolved pan.
    pub fn begin_drag(&mut self, natural: [f32; 2], viewport: [f32; 2], padding: f32) {
        let current = self.resolve(natural, viewport, padding);
        self.drag_from = Some(current.pan);
        self.dragging = true;
    }

    /// Updates a drag pan using total pointer travel since press.
    pub fn drag_to(
        &mut self,
        travel: [f32; 2],
        natural: [f32; 2],
        viewport: [f32; 2],
        padding: f32,
    ) -> bool {
        let Some(from) = self.drag_from else { return false };
        if !travel[0].is_finite() || !travel[1].is_finite() {
            return false;
        }
        let current = self.resolve(natural, viewport, padding);
        let target = [from[0] + travel[0], from[1] + travel[1]];
        let old_manual = self.manual_zoom;
        self.manual_zoom = Some(current.scale);
        self.pan = target;
        let resolved = self.resolve(natural, viewport, padding);
        let changed = (resolved.pan[0] - current.pan[0]).abs() > 1e-5
            || (resolved.pan[1] - current.pan[1]).abs() > 1e-5;
        if !changed {
            self.manual_zoom = old_manual;
            self.pan = current.pan;
            return false;
        }
        self.pan = resolved.pan;
        true
    }

    pub fn end_drag(&mut self) {
        self.drag_from = None;
        self.dragging = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_keeps_aspect_never_upscales_and_respects_padding() {
        assert_eq!(fit_scale([100.0, 50.0], [600.0, 400.0], 16.0), 1.0);
        let fit = fit_scale([1000.0, 500.0], [600.0, 400.0], 16.0);
        assert!((fit - 568.0 / 1000.0).abs() < 1e-5);
        assert_eq!(fit_scale([10.0, 10.0], [0.0, 0.0], 16.0), 1.0);
        assert_eq!(fit_scale([10_000.0, 10_000.0], [100.0, 100.0], 16.0), MIN_ZOOM);
    }

    #[test]
    fn resolve_centres_fit_and_clamps_pan_to_overflow() {
        let state = ImageViewState::default();
        let r = state.resolve([200.0, 100.0], [600.0, 400.0], 16.0);
        assert_eq!(r.scale, 1.0);
        assert_eq!(r.pan, [0.0, 0.0]);
        assert_eq!(r.origin, [200.0, 150.0]);
        assert!(!r.zoomed);

        let mut state = ImageViewState::default();
        assert!(state.actual_size([2000.0, 1000.0], [600.0, 400.0], 16.0));
        let r = state.resolve([2000.0, 1000.0], [600.0, 400.0], 16.0);
        assert_eq!(r.scale, 1.0);
        assert_eq!(r.pan, [0.0, 0.0]);
        assert!(state.pan_by([9999.0, -9999.0], [2000.0, 1000.0], [600.0, 400.0], 16.0));
        let r = state.resolve([2000.0, 1000.0], [600.0, 400.0], 16.0);
        assert_eq!(r.pan, [700.0, -300.0]);
        assert_eq!(r.origin, [0.0, -600.0]);
    }

    #[test]
    fn zoom_limits_hold_at_10_and_1600_percent() {
        let mut state = ImageViewState::default();
        let natural = [1000.0, 1000.0];
        let viewport = [500.0, 500.0];
        for _ in 0..100 {
            state.zoom_step(-1, natural, viewport, 16.0);
        }
        assert!((state.resolve(natural, viewport, 16.0).scale - MIN_ZOOM).abs() < 1e-5);
        assert_eq!(state.percent(natural, viewport, 16.0), 10);
        for _ in 0..100 {
            state.zoom_step(1, natural, viewport, 16.0);
        }
        assert!((state.resolve(natural, viewport, 16.0).scale - MAX_ZOOM).abs() < 1e-5);
        assert_eq!(state.percent(natural, viewport, 16.0), 1600);
    }

    #[test]
    fn zoom_anchors_the_point_under_the_pointer() {
        let mut state = ImageViewState::default();
        let natural = [1000.0, 1000.0];
        let viewport = [800.0, 600.0];
        state.actual_size(natural, viewport, 16.0);
        let before = state.resolve(natural, viewport, 16.0);
        let anchor = [600.0, 150.0];
        assert!(state.zoom_by(2.0, Some(anchor), natural, viewport, 16.0));
        let after = state.resolve(natural, viewport, 16.0);
        // Viewport-centre relative anchor maps to the same image-local point at both scales.
        let a = [anchor[0] - viewport[0] * 0.5, anchor[1] - viewport[1] * 0.5];
        let p_before = [
            (a[0] - before.pan[0]) / before.scale,
            (a[1] - before.pan[1]) / before.scale,
        ];
        let p_after = [
            (a[0] - after.pan[0]) / after.scale,
            (a[1] - after.pan[1]) / after.scale,
        ];
        assert!((p_before[0] - p_after[0]).abs() < 1e-3);
        assert!((p_before[1] - p_after[1]).abs() < 1e-3);
    }

    #[test]
    fn fit_and_actual_and_drag_transitions() {
        let mut state = ImageViewState::default();
        let natural = [2000.0, 1000.0];
        let viewport = [600.0, 400.0];
        let fit = state.resolve(natural, viewport, 16.0);
        assert!(fit.scale < 1.0);
        assert!(state.actual_size(natural, viewport, 16.0));
        let actual = state.resolve(natural, viewport, 16.0);
        assert_eq!(actual.scale, 1.0);
        state.begin_drag(natural, viewport, 16.0);
        assert!(state.dragging);
        assert!(state.drag_to([120.0, -60.0], natural, viewport, 16.0));
        assert_eq!(state.resolve(natural, viewport, 16.0).pan, [120.0, -60.0]);
        state.end_drag();
        assert!(!state.dragging);
        assert!(state.fit());
        assert!(state.is_fit());
        assert!(!state.fit());
        assert_eq!(state.resolve(natural, viewport, 16.0).pan, [0.0, 0.0]);
    }

    #[test]
    fn panning_at_fit_does_nothing_and_does_not_turn_on_manual_zoom() {
        let mut state = ImageViewState::default();
        let natural = [200.0, 100.0];
        let viewport = [600.0, 400.0];
        assert!(!state.pan_by([40.0, 40.0], natural, viewport, 16.0));
        assert!(state.is_fit());
    }
}
