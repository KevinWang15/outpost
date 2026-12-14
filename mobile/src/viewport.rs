//! Cell coordinates relative to the live grid. Negative rows are scrollback.
use super::Viewer;

/// Extra points above the full-grid view. A zero offset follows changes to
/// the remote geometry, phone orientation and available keyboard space.
#[derive(Default)]
pub struct Zoom {
    extra: f32,
}

pub struct Layout {
    pub scale: f32,
    pub visible_cols: f32,
    pub visible_rows: f32,
}

impl Zoom {
    pub const BASE_SIZE: f32 = 10.125;
    const MAX_SIZE: f32 = 24.;

    pub fn adjust(&mut self, points: f32) {
        self.extra = (self.extra + points).max(0.);
    }

    /// The available space is measured in cells of the unscaled terminal font.
    pub fn layout(&mut self, viewer: &Viewer, width: f32, height: f32) -> Layout {
        self.layout_at(viewer, width, height, Self::BASE_SIZE, false)
    }

    pub fn layout_at(
        &mut self,
        viewer: &Viewer,
        width: f32,
        height: f32,
        points: f32,
        typing: bool,
    ) -> Layout {
        let cols = viewer.columns() as f32;
        let rows = viewer.rows() as f32;
        // The keyboard can leave only a couple of rows in landscape. Keep
        // the line readable and let the viewport follow the cursor while
        // the remote grid resizes, or indefinitely for a fixed replay.
        let fit_width = (width / cols).min(1.);
        let fit = if typing {
            fit_width
        } else {
            fit_width.min(height / rows)
        };
        self.extra = self.extra.min(Self::MAX_SIZE - fit * points);
        let scale = fit + self.extra / points;
        // Keep an exact fit from losing its last row to floating-point rounding.
        let visible = |space: f32, cells: f32| {
            let count = space / scale;
            if self.extra == 0. {
                count.max(cells)
            } else {
                count
            }
        };
        Layout {
            scale,
            visible_cols: visible(width, cols),
            visible_rows: if typing {
                height / scale
            } else {
                visible(height, rows)
            },
        }
    }
}

#[derive(Default, Debug, Clone, Copy)]
pub struct Viewport {
    left: f32,
    top: f32,
    scrolled_up: bool,
}

impl Viewport {
    pub fn at_live_end(&self) -> bool {
        !self.scrolled_up
    }

    /// Center a search result without forcing a resize or scrolling past the grid.
    pub fn reveal(&mut self, col: usize, row: i32, width: f32, height: f32) {
        self.left = (col as f32 - width / 2.).floor();
        let center = row as f32 - height / 2.;
        self.top = if row >= 0 { center.max(0.) } else { center }.floor();
        self.scrolled_up = true;
    }

    pub fn pan(&mut self, columns: f32, rows: f32) {
        self.left += columns;
        self.top += rows;
        self.scrolled_up |= rows != 0.;
    }

    /// Move only the viewer's display offset. Return the sub-grid translation
    /// for the painter. Only the unzoomed layout may request a PTY resize.
    pub fn position(&mut self, viewer: &mut Viewer, width: f32, height: f32) -> (f32, f32) {
        self.position_with_keyboard(viewer, width, height, false)
    }

    pub fn position_with_keyboard(
        &mut self,
        viewer: &mut Viewer,
        width: f32,
        height: f32,
        composing: bool,
    ) -> (f32, f32) {
        self.left = self
            .left
            .clamp(0., (viewer.columns() as f32 - width).max(0.));
        // Keep the live rows in view on rotation and keyboard transitions
        // unless the reader has explicitly scrolled back.
        let rows = height.floor().max(1.);
        let bottom = (viewer.rows() as f32 - rows).max(0.);
        self.top = if self.scrolled_up {
            self.top.clamp(-(viewer.history_size() as f32), bottom)
        } else if composing {
            // In landscape the IME may leave only one or two rows. Prefer
            // the live prompt over blank lines at the bottom of the grid.
            (viewer.term().grid().cursor.point.line.0 as f32 + 1. - rows).clamp(0., bottom)
        } else {
            bottom
        };
        self.scrolled_up &= self.top < bottom;
        // The VT grid presents complete rows. Use a fractional offset when
        // panning across an oversized screen, snapping at history boundaries.
        viewer.set_display_offset((-self.top).max(0.).round() as usize);
        (self.left, self.top.max(0.))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::Example;

    #[test]
    fn fit_tracks_both_axes_and_remote_geometry_without_resizing() {
        let mut viewer = Example::Compact.open();
        let mut zoom = Zoom::default();
        assert_eq!(zoom.layout(&viewer, 51., 42.).scale, 1.);
        viewer.geometry(204, 48);
        // Without a keyboard, the whole grid fits in either orientation.
        for (width, height, scale) in [(51., 42., 0.25), (100., 6., 0.125)] {
            let layout = zoom.layout(&viewer, width, height);
            assert_eq!(layout.scale, scale);
            assert!(layout.visible_cols >= 204. && layout.visible_rows >= 48.);
            let mut viewport = Viewport::default();
            viewport.pan(200., 40.);
            assert_eq!(
                viewport.position(&mut viewer, layout.visible_cols, layout.visible_rows),
                (0., 0.)
            );
            assert_eq!((viewer.columns(), viewer.rows()), (204, 48));
        }
    }

    #[test]
    fn zoom_returns_to_fit_and_reverses_immediately_at_the_limit() {
        let viewer = Example::Desktop.open();
        let mut zoom = Zoom::default();
        let fit = zoom.layout(&viewer, 43., 35.);
        zoom.adjust(1.);
        assert!(zoom.layout(&viewer, 43., 35.).visible_cols < 180.);
        zoom.adjust(-2.);
        assert_eq!(zoom.layout(&viewer, 43., 35.).scale, fit.scale);
        zoom.adjust(100.);
        let size = zoom.layout(&viewer, 43., 35.).scale * Zoom::BASE_SIZE;
        assert!((size - Zoom::MAX_SIZE).abs() < 1e-5);
        zoom.adjust(-1.);
        let smaller = zoom.layout(&viewer, 43., 35.).scale * Zoom::BASE_SIZE;
        assert!((smaller - (size - 1.)).abs() < 1e-5);
    }

    #[test]
    fn landscape_keyboard_keeps_the_prompt_visible_and_respects_scroll() {
        let mut viewer = Example::Compact.open();
        viewer.output(b"\x1b[20;1Hprompt");
        let mut viewport = Viewport::default();
        assert_eq!(
            viewport.position_with_keyboard(&mut viewer, 82., 1.7, true),
            (0., 19.)
        );
        assert_eq!(
            viewport.position_with_keyboard(&mut viewer, 82., 3., true),
            (0., 17.)
        );
        viewport.pan(0., -4.);
        assert_eq!(
            viewport.position_with_keyboard(&mut viewer, 82., 3., true),
            (0., 13.)
        );
        assert_eq!(viewport.position(&mut viewer, 42., 30.), (0., 0.));
        assert_eq!((viewer.columns(), viewer.rows()), (42, 24));
    }

    #[test]
    fn typing_fits_the_line_then_dismissal_restores_the_whole_grid() {
        let mut viewer = Example::Compact.open();
        viewer.output(b"\x1b[20;1Hprompt");
        let mut zoom = Zoom::default();
        let mut viewport = Viewport::default();
        let typing = zoom.layout_at(&viewer, 90., 3., Zoom::BASE_SIZE, true);
        assert_eq!(typing.scale, 1.);
        assert_eq!(typing.visible_rows, 3.);
        assert_eq!(
            viewport.position_with_keyboard(
                &mut viewer,
                typing.visible_cols,
                typing.visible_rows,
                true
            ),
            (0., 17.)
        );
        let narrow = zoom.layout_at(&viewer, 21., 3., Zoom::BASE_SIZE, true);
        assert_eq!(
            (narrow.scale, narrow.visible_cols, narrow.visible_rows),
            (0.5, 42., 6.)
        );
        let reading = zoom.layout(&viewer, 90., 3.);
        assert_eq!(reading.visible_rows, 24.);
        assert_eq!(
            viewport.position(&mut viewer, reading.visible_cols, reading.visible_rows),
            (0., 0.)
        );
    }

    #[test]
    fn resizing_the_view_only_changes_its_bounds() {
        let mut viewer = Example::Desktop.open();
        let mut viewport = Viewport {
            left: 173.,
            top: 16.,
            scrolled_up: true,
        };
        assert_eq!(viewport.position(&mut viewer, 40., 12.), (140., 12.));
        assert_eq!(viewport.position(&mut viewer, 90., 32.), (90., 0.));
        assert_eq!((viewer.columns(), viewer.rows()), (180, 24));
    }

    #[test]
    fn keyboard_tracks_the_live_bottom_unless_reading_history() {
        let mut viewer = Example::Compact.open();
        let mut viewport = Viewport::default();
        assert_eq!(viewport.position(&mut viewer, 42., 26.), (0., 0.));
        assert_eq!(viewport.position(&mut viewer, 42., 16.), (0., 8.));
        viewport.pan(0., -3.);
        assert_eq!(viewport.position(&mut viewer, 42., 16.), (0., 5.));
        assert_eq!(viewport.position(&mut viewer, 42., 14.), (0., 5.));
        viewport.pan(0., 12.);
        assert_eq!(viewport.position(&mut viewer, 42., 14.), (0., 10.));
        assert_eq!(viewport.position(&mut viewer, 42., 24.), (0., 0.));
    }

    #[test]
    fn finger_pan_reaches_history_and_returns_to_the_same_cursor() {
        let mut viewer = Example::Compact.open();
        viewer.output("one line\r\n".repeat(50).as_bytes());
        let cursor = viewer.term().grid().cursor.point;
        let mut viewport = Viewport {
            left: 0.,
            top: -1000.,
            scrolled_up: true,
        };
        viewport.position(&mut viewer, 42., 24.);
        assert!(viewer.term().grid().display_offset() > 0);
        assert_eq!(viewer.term().grid().display_offset(), viewer.history_size());
        viewport.top = 0.;
        viewport.position(&mut viewer, 42., 24.);
        assert_eq!(viewer.term().grid().display_offset(), 0);
        assert_eq!(viewer.term().grid().cursor.point, cursor);
    }
}
