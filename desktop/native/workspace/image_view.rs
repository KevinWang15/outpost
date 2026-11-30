//! Zoom and pan for the file viewer: where an image sits on its stage, as pure
//! functions of the image's natural size and the stage's size.

use gpui::{Point, Size, point, size};

/// The most an image is enlarged: eight display pixels per image pixel.
pub(super) const MAX_SCALE: f32 = 8.;
/// One zoom step, for buttons and keys.
pub(super) const STEP: f32 = 1.25;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ImageView {
    /// The image's size in its own pixels.
    pub natural: Size<f32>,
    /// Display pixels per image pixel; `None` fits the stage and follows its size.
    pub scale: Option<f32>,
    /// The image center's offset from the stage center, in display pixels.
    pub offset: Point<f32>,
}

impl ImageView {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            natural: size(width.max(1) as f32, height.max(1) as f32),
            scale: None,
            offset: point(0., 0.),
        }
    }

    /// The scale that shows the whole image, never enlarged past its own size.
    pub fn fit(&self, stage: Size<f32>) -> f32 {
        let fit = (stage.width / self.natural.width).min(stage.height / self.natural.height);
        fit.clamp(f32::MIN_POSITIVE, 1.)
    }

    pub fn scale(&self, stage: Size<f32>) -> f32 {
        self.scale.unwrap_or_else(|| self.fit(stage))
    }

    pub fn fitted(&self) -> bool {
        self.scale.is_none()
    }

    /// Whole percent of the image's own size, as the zoom control shows it.
    pub fn percent(&self, stage: Size<f32>) -> u32 {
        (self.scale(stage) * 100.).round() as u32
    }

    /// Scale by `factor`, keeping the image point under `anchor` (relative to the
    /// stage center) where it is. Zooming out stops at the fit, which then follows
    /// the stage again.
    pub fn zoom(&mut self, factor: f32, anchor: Point<f32>, stage: Size<f32>) {
        let from = self.scale(stage);
        self.zoom_to(Some(from * factor), anchor, stage)
    }

    /// Show the image at `scale` (`None` fits it), anchored as [`Self::zoom`] is.
    pub fn zoom_to(&mut self, scale: Option<f32>, anchor: Point<f32>, stage: Size<f32>) {
        let from = self.scale(stage);
        let fit = self.fit(stage);
        let to = scale.unwrap_or(fit).clamp(fit, MAX_SCALE.max(fit));
        let ratio = to / from;
        self.offset = point(
            anchor.x - (anchor.x - self.offset.x) * ratio,
            anchor.y - (anchor.y - self.offset.y) * ratio,
        );
        self.scale = ((to - fit).abs() > fit * 1e-4).then_some(to);
        self.clamp(stage);
    }

    /// Fit, or show the image at its own size (twice that for one that fits at
    /// its own size), around `anchor`: what a double-click does.
    pub fn toggle(&mut self, anchor: Point<f32>, stage: Size<f32>) {
        if self.fitted() {
            let fit = self.fit(stage);
            self.zoom_to(Some(if fit < 1. { 1. } else { 2. }), anchor, stage)
        } else {
            self.zoom_to(None, anchor, stage)
        }
    }

    /// Move the image by `delta` display pixels, within what the stage can show.
    pub fn pan(&mut self, delta: Point<f32>, stage: Size<f32>) {
        self.offset = point(self.offset.x + delta.x, self.offset.y + delta.y);
        self.clamp(stage)
    }

    /// The image is larger than the stage, so it can be dragged.
    pub fn can_pan(&self, stage: Size<f32>) -> bool {
        let shown = self.shown(stage);
        shown.width > stage.width + 0.5 || shown.height > stage.height + 0.5
    }

    /// Where the image is drawn: its top-left corner relative to the stage's, and its size.
    /// The offset is kept within what this stage shows, as the stage may have
    /// changed size since the image was last moved.
    pub fn frame(&self, stage: Size<f32>) -> (Point<f32>, Size<f32>) {
        let mut view = *self;
        view.clamp(stage);
        let shown = view.shown(stage);
        (
            point(
                (stage.width - shown.width) / 2. + view.offset.x,
                (stage.height - shown.height) / 2. + view.offset.y,
            ),
            shown,
        )
    }

    /// Between two views, `t` of the way (0 to 1): the scale moves evenly in
    /// proportion, so each frame of a zoom looks like the same step.
    pub fn between(from: &Self, to: &Self, t: f32, stage: Size<f32>) -> Self {
        let (a, b) = (from.scale(stage), to.scale(stage));
        let mut view = *to;
        view.scale = Some(a * (b / a).powf(t));
        view.offset = point(
            from.offset.x + (to.offset.x - from.offset.x) * t,
            from.offset.y + (to.offset.y - from.offset.y) * t,
        );
        view
    }

    fn shown(&self, stage: Size<f32>) -> Size<f32> {
        let scale = self.scale(stage);
        size(self.natural.width * scale, self.natural.height * scale)
    }

    /// An image smaller than the stage stays centered; a larger one keeps its
    /// edges at or past the stage's.
    fn clamp(&mut self, stage: Size<f32>) {
        let shown = self.shown(stage);
        let limit = |shown: f32, stage: f32, offset: f32| {
            let room = ((shown - stage) / 2.).max(0.);
            offset.clamp(-room, room)
        };
        self.offset = point(
            limit(shown.width, stage.width, self.offset.x),
            limit(shown.height, stage.height, self.offset.y),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAGE: Size<f32> = Size {
        width: 800.,
        height: 600.,
    };

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn an_image_fits_its_stage_but_is_never_enlarged_to_fit() {
        let large = ImageView::new(1600, 1200);
        assert!(close(large.fit(STAGE), 0.5));
        assert_eq!(large.frame(STAGE), (point(0., 0.), size(800., 600.)));
        let small = ImageView::new(200, 100);
        assert!(close(small.fit(STAGE), 1.));
        assert_eq!(small.frame(STAGE), (point(300., 250.), size(200., 100.)));
        assert!(!large.can_pan(STAGE) && !small.can_pan(STAGE));
        // Fitted, it follows the stage.
        assert!(close(large.scale(size(400., 300.)), 0.25));
    }

    #[test]
    fn zooming_keeps_the_point_under_the_cursor_in_place() {
        let mut view = ImageView::new(1600, 1200);
        let anchor = point(200., -100.);
        // The image point under the anchor, before and after.
        let under = |v: &ImageView| {
            let s = v.scale(STAGE);
            point((anchor.x - v.offset.x) / s, (anchor.y - v.offset.y) / s)
        };
        let before = under(&view);
        view.zoom(2., anchor, STAGE);
        assert!(close(view.scale(STAGE), 1.));
        let after = under(&view);
        assert!(close(before.x, after.x) && close(before.y, after.y));
        assert!(view.can_pan(STAGE));
        assert_eq!(view.percent(STAGE), 100);
    }

    #[test]
    fn a_zoomed_image_stays_within_a_stage_that_shrank_or_grew() {
        let mut view = ImageView::new(1600, 1200);
        view.zoom_to(Some(1.), point(0., 0.), STAGE);
        view.pan(point(-10_000., -10_000.), STAGE);
        // Panned to its bottom-right corner on an 800 x 600 stage.
        assert_eq!(view.frame(STAGE), (point(-800., -600.), size(1600., 1200.)));
        // On a larger stage the same corner meets the stage's edge rather than
        // leaving a gap; on one larger than the image, the image is centered.
        let large = size(1200., 1000.);
        assert_eq!(view.frame(large), (point(-400., -200.), size(1600., 1200.)));
        let huge = size(2000., 1600.);
        assert_eq!(view.frame(huge).0, point(200., 200.));
    }

    #[test]
    fn zoom_stops_at_the_fit_and_at_eight_times() {
        let mut view = ImageView::new(1600, 1200);
        view.zoom(100., point(0., 0.), STAGE);
        assert!(close(view.scale(STAGE), MAX_SCALE));
        view.zoom(0.0001, point(300., 300.), STAGE);
        assert!(
            view.fitted(),
            "zooming out to the fit follows the stage again"
        );
        assert_eq!(view.offset, point(0., 0.));
    }

    #[test]
    fn panning_stays_within_the_image_and_centers_what_fits() {
        let mut view = ImageView::new(1600, 1200);
        view.zoom_to(Some(1.), point(0., 0.), STAGE);
        view.pan(point(10_000., -10_000.), STAGE);
        // Its edges stop at the stage's: (1600 - 800) / 2 and (1200 - 600) / 2.
        assert_eq!(view.offset, point(400., -300.));
        assert_eq!(view.frame(STAGE).0, point(0., -600.));
        // A wide image zoomed to the stage's width pans only sideways.
        let mut wide = ImageView::new(1600, 200);
        wide.zoom_to(Some(1.), point(0., 0.), STAGE);
        wide.pan(point(-50., 80.), STAGE);
        assert_eq!(wide.offset, point(-50., 0.));
    }

    #[test]
    fn a_double_click_toggles_between_fit_and_actual_size() {
        let mut view = ImageView::new(1600, 1200);
        view.toggle(point(100., 50.), STAGE);
        assert!(close(view.scale(STAGE), 1.));
        view.toggle(point(100., 50.), STAGE);
        assert!(view.fitted());
        let mut small = ImageView::new(200, 100);
        small.toggle(point(0., 0.), STAGE);
        assert!(close(small.scale(STAGE), 2.));
    }

    #[test]
    fn an_animated_zoom_moves_by_equal_proportions() {
        let from = ImageView::new(1600, 1200);
        let mut to = from;
        to.zoom_to(Some(2.), point(0., 0.), STAGE);
        let mid = ImageView::between(&from, &to, 0.5, STAGE);
        assert!(close(mid.scale(STAGE), 1.), "halfway from 0.5 to 2 is 1");
        assert_eq!(ImageView::between(&from, &to, 1., STAGE).scale, Some(2.));
    }
}
