//! Paint the shared native terminal into a clipped, pannable phone viewport.
use super::{Bitmap, MUTED, Page, Phone, Status, Tool, decode};
use crate::replay::IMAGE_ID;
use crate::viewport::Layout;
use alacritty_terminal::term::TermMode;
use gpui::{prelude::*, *};
use outpost_terminal_view::keys::encode_mouse_sequence;
use outpost_terminal_view::paint::{Grid, cell_size};
use outpost_vt::{colors, inline_image::MAX_CONCURRENT_LOADS};

pub(super) const GUTTER: f32 = 12.;

pub(super) enum ImageState {
    Loading,
    Ready(Bitmap),
    Failed,
}

impl Phone {
    pub(super) fn decode_inline(
        &mut self,
        id: String,
        mime: String,
        data: impl AsRef<[u8]> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let key = self.selected.as_ref().map(|s| s.id.clone());
        cx.spawn(async move |this, cx| {
            let image = cx
                .background_executor()
                .spawn(async move { decode(&mime, data.as_ref()) })
                .await;
            let _ = this.update(cx, |s, cx| {
                if key.as_ref() == s.selected.as_ref().map(|s| &s.id)
                    && let Some(state) = s.images.get_mut(&id)
                {
                    *state = image.map_or(ImageState::Failed, ImageState::Ready);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // Only Keys mode turns a tap into a click. Elsewhere a tap opens the keyboard.
    fn mouse_click(&self, position: Point<Pixels>) -> bool {
        let term = self.screen.viewer.term();
        let mode = *term.mode();
        if !mode.intersects(TermMode::MOUSE_MODE) || term.grid().display_offset() != 0 {
            return false;
        }
        let (Some(grid), Some(live)) = (self.grid, self.live.as_ref().filter(|l| l.can_send()))
        else {
            return false;
        };
        let p = position - grid.origin;
        let x = (p.x / grid.cell.width).floor() as usize + 1;
        let y = (p.y / grid.cell.height).floor() as usize + 1;
        if p.x < px(0.)
            || p.y < px(0.)
            || x > self.screen.viewer.columns()
            || y > self.screen.viewer.rows()
        {
            return false;
        }
        if let (Some(mut down), Some(up)) = (
            encode_mouse_sequence(mode, 0, x, y, false, 0),
            encode_mouse_sequence(mode, 0, x, y, true, 0),
        ) {
            down.extend(up);
            live.key(down);
        }
        true
    }

    fn paint_images(&mut self, grid: Grid, w: &mut Window) {
        let runs = self.screen.viewer.visible_images();
        let live = self
            .live
            .as_ref()
            .filter(|live| live.status == Status::Online);
        // A single image can span many rows. Count pending requests once per
        // frame and keep them until completion even if the user scrolls away.
        let mut loading = 0;
        self.images.retain(|id, state| {
            if matches!(state, ImageState::Loading) {
                loading += 1;
                return true;
            }
            runs.iter().any(|run| run.tile.id == *id)
        });
        for run in runs {
            let id = &run.tile.id;
            let bitmap = if self.page == Page::Preview && id == IMAGE_ID {
                &self.logo
            } else {
                match self.images.get(id) {
                    Some(ImageState::Ready(bitmap)) => bitmap,
                    Some(ImageState::Loading | ImageState::Failed) => continue,
                    None => {
                        if let Some(live) = live
                            && loading < MAX_CONCURRENT_LOADS
                        {
                            live.image(id);
                            self.images.insert(run.tile.id, ImageState::Loading);
                            loading += 1;
                        }
                        continue;
                    }
                }
            };
            let (image, width, height) = bitmap;
            grid.paint_image(run, image, *width, *height, w);
        }
    }

    fn paint(&mut self, bounds: Bounds<Pixels>, w: &mut Window, cx: &mut Context<Self>) {
        if bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
            self.grid = None;
            return;
        }
        let points = self.preferences.font_size;
        let base = cell_size(points, cx.text_system());
        let width = bounds.size.width / base.width;
        let height = bounds.size.height / base.height;
        // Dictation temporarily borrows space from the viewport, leaving the
        // remote grid untouched and the last line visible above the preview.
        let measured_height = if self.dictation.busy() {
            height + px(super::dictation::PREVIEW_HEIGHT) / base.height
        } else {
            height
        };
        if w.is_window_active()
            && let Some(live) = &mut self.live
            && let Some(delay) = live.layout(width, measured_height)
            && self.resize_timer.is_none()
        {
            // Keyboard animation already produces layout events. Wake once to
            // remeasure a quiet screen, without repainting at display rate.
            self.resize_timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(delay).await;
                let _ = this.update(cx, |s, cx| {
                    s.resize_timer = None;
                    cx.notify();
                });
            }));
        }
        if !self.screen.ready {
            return;
        }
        // Scale the measured cell and the glyphs together. Rounding each line
        // height back to whole points can push the last row off the screen.
        let typing = matches!(self.tool, Tool::Compose | Tool::Direct | Tool::Keys);
        let Layout {
            scale,
            row_scale,
            visible_cols,
            visible_rows,
        } = self
            .zoom
            .layout_at(&self.screen.viewer, width, height, points, typing);
        let font_size = points * scale;
        let cell = size(base.width * scale, base.height * row_scale);
        if std::mem::take(&mut self.inspection.reveal)
            && let Some(m) = self.inspection.current()
        {
            self.viewport.reveal(
                m.start().column.0,
                m.start().line.0,
                visible_cols,
                visible_rows,
            );
        }
        let (left, top) = self.viewport.position_with_keyboard(
            &mut self.screen.viewer,
            visible_cols,
            visible_rows,
            typing,
        );
        let grid = Grid {
            origin: bounds.origin - point(cell.width * left, cell.height * top),
            cell,
            font_size,
        };
        self.grid = Some(grid);
        w.with_content_mask(Some(ContentMask::new(bounds)), |w| {
            grid.paint_cells(
                self.screen.viewer.term(),
                true,
                outpost_terminal_view::Highlights {
                    matches: &self.inspection.matches,
                    active: self.inspection.current(),
                    palette: outpost_terminal_view::NEUTRAL_HIGHLIGHTS,
                },
                w,
                cx,
            );
            self.paint_images(grid, w);
            grid.paint_cursor(self.screen.viewer.term(), true, &self.ime.marked, w, cx);
        });

        // Indicate the visible columns when zoomed in.
        let columns = self.screen.viewer.columns() as f32;
        if visible_cols + 0.5 < columns {
            let unit = bounds.size.width / columns;
            let thumb = Bounds::new(
                point(bounds.left() + unit * left, bounds.bottom() - px(3.)),
                size(unit * visible_cols, px(3.)),
            );
            w.paint_quad(fill(thumb, rgba(0xffffff55)).corner_radii(px(2.)));
        }
    }

    pub(super) fn terminal(&self, tight: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let surface = div()
            .id("screen")
            .flex_1()
            .min_h_0()
            .bg(rgb(colors::BG))
            .px(px(GUTTER))
            .pt(px(if tight { 4. } else { 12. }))
            .overflow_hidden()
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, w, cx| {
                        let phone = view.read(cx);
                        if phone.tool == Tool::Direct && phone.can_type() {
                            let focus = phone.focus.clone();
                            w.handle_input(
                                &focus,
                                ElementInputHandler::new(bounds, view.clone()),
                                cx,
                            );
                        }
                        view.update(cx, |s, cx| s.paint(bounds, w, cx));
                    },
                )
                .size_full(),
            );
        // The socket needs a measured grid before it can request a checkpoint.
        // Reserve the toolbar so the first frame already has the final size.
        if !self.screen.ready {
            let loading = self.job.is_some()
                || self
                    .live
                    .as_ref()
                    .is_some_and(|l| l.status != Status::Closed);
            return surface
                .relative()
                .mb(px(super::chrome::TOOLBAR_HEIGHT))
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(15.))
                        .text_color(rgb(MUTED))
                        .child(if loading {
                            "Restoring terminal…"
                        } else {
                            "Session unavailable"
                        }),
                );
        }
        surface
            .when(
                self.screen.loading_history && self.tool != Tool::Find,
                |s| {
                    s.relative().child(
                        div()
                            .absolute()
                            .top(px(6.))
                            .right(px(GUTTER))
                            .rounded_full()
                            .bg(rgb(super::PANEL))
                            .text_color(rgb(MUTED))
                            .text_size(px(12.))
                            .px(px(10.))
                            .py(px(3.))
                            .child("Loading earlier lines…"),
                    )
                },
            )
            .on_click(cx.listener(|s, e: &ClickEvent, w, cx| match s.tool {
                Tool::None | Tool::Direct | Tool::Compose => s.type_here(w, cx),
                Tool::Find => s.dismiss_keyboard(w, cx),
                Tool::Keys => {
                    if !s.mouse_click(e.position()) {
                        s.type_here(w, cx);
                    }
                }
                Tool::Select => {
                    let Some(grid) = s.grid else { return };
                    let at = e.position() - grid.origin;
                    if at.x >= px(0.) && at.y >= px(0.) {
                        s.inspection.select(
                            &s.screen.viewer,
                            (at.x / grid.cell.width) as usize,
                            (at.y / grid.cell.height) as i32,
                        );
                        cx.notify();
                    }
                }
            }))
            // A touch that catches a fling stops the terminal. Only a fresh
            // click above should change input modes or dismiss a draft.
            .on_scroll(cx.listener(|s, e: &ScrollEvent, _, cx| {
                s.scroll_terminal(e, cx);
                cx.stop_propagation();
            }))
            .on_pinch(cx.listener(|s, e: &PinchEvent, _, cx| {
                let Some(grid) = s.grid else { return };
                s.zoom.adjust(e.delta * grid.font_size);
                cx.notify();
                cx.stop_propagation();
            }))
    }
}
