use super::Pane;
use alacritty_terminal::{grid::Dimensions, term::TermMode};
use gpui::*;
use outpost_terminal_view::paint::Grid;

impl Pane {
    /// Draw the image tiles the visible cells carry, over their text. Images not
    /// loaded yet are requested from the session once.
    fn paint_inline_images(&mut self, grid: Grid, w: &mut Window) {
        use super::inline_image::{Loaded, MAX_CONCURRENT_LOADS};
        if !self.stream.has_images() {
            return;
        }
        let runs = self.stream.visible_images(&self.term);
        let mut wanted = Vec::new();
        for run in runs {
            match self.inline_images.images.get(&run.tile.id) {
                Some(Loaded::Ready {
                    image,
                    width,
                    height,
                    ..
                }) => {
                    grid.paint_image(run, image, *width, *height, w);
                }
                Some(Loaded::Retry { waiting: false, .. }) | None => wanted.push(run.tile.id),
                Some(_) => {}
            }
        }
        if self.connection != super::ConnectionState::Connected {
            return;
        }
        let mut in_flight = self
            .inline_images
            .images
            .values()
            .filter(|state| matches!(state, Loaded::Loading { .. }))
            .count();
        for id in wanted {
            if in_flight >= MAX_CONCURRENT_LOADS {
                break;
            }
            let attempts = match self.inline_images.images.get(&id) {
                None => 0,
                Some(Loaded::Retry {
                    attempts,
                    waiting: false,
                }) => *attempts,
                Some(_) => continue,
            };
            self.inline_images.images.insert(
                id.clone(),
                Loaded::Loading {
                    generation: self.inline_images.generation,
                    attempts,
                },
            );
            in_flight += 1;
            self.command("inlineImage", serde_json::json!({ "id": id }));
        }
    }

    fn paint_kitty_images(&self, grid_origin: Point<Pixels>, w: &mut Window) {
        use super::inline_image::{Loaded, fit};
        if self.term.grid().display_offset() != 0 {
            return;
        }
        let alternate = self.term.mode().contains(TermMode::ALT_SCREEN);
        let (cw, ch) = (f32::from(self.cell.width), f32::from(self.cell.height));
        let (cols, rows) = (self.term.columns(), self.term.screen_lines());
        for (placement, loaded) in self.kitty_images.visible(alternate) {
            let Loaded::Ready {
                image,
                width,
                height,
                ..
            } = loaded
            else {
                continue;
            };
            let (col, row) = (placement.position.col, placement.position.row);
            if col >= cols || row >= rows {
                continue;
            }
            let origin = grid_origin + point(px(col as f32 * cw), px(row as f32 * ch));
            let cells = Bounds::new(
                origin,
                size(
                    px(placement.cols.min(cols - col) as f32 * cw),
                    px(placement.rows.min(rows - row) as f32 * ch),
                ),
            );
            let (wider, taller) = fit(
                *width,
                *height,
                placement.cols as f32 * cw,
                placement.rows as f32 * ch,
            );
            let image_bounds = Bounds::new(origin, size(px(wider), px(taller)));
            let _ = w.paint_image(
                cells,
                image_bounds,
                Corners::default(),
                image.clone(),
                0,
                false,
            );
        }
    }

    pub(crate) fn draw_at(&mut self, grid_origin: Point<Pixels>, w: &mut Window, cx: &mut App) {
        if !self.grid_visible {
            return;
        }
        self.refresh_search_if_dirty();
        let grid = Grid {
            cell: self.cell,
            origin: grid_origin,
            font_size: self.font_size,
        };
        let focused = self.focus.is_focused(w);
        let active_match = self.search.current.and_then(|i| self.search.matches.get(i));
        grid.paint_cells(
            &self.term,
            focused,
            outpost_terminal_view::Highlights {
                matches: &self.search.matches,
                active: active_match,
                palette: outpost_terminal_view::DESKTOP_HIGHLIGHTS,
            },
            w,
            cx,
        );
        self.paint_inline_images(grid, w);
        self.paint_kitty_images(grid_origin, w);
        grid.paint_cursor(&self.term, focused, &self.marked, w, cx);
        self.paint_scrollbar(w);
    }
}

#[cfg(test)]
mod tests {
    use crate::terminal::tests::term_with;
    use alacritty_terminal::term::cell::Flags;
    use gpui::{TextSystem, WindowTextSystem, px};
    use outpost_terminal_view::{paint::terminal_font, plan_draw_runs};
    use std::sync::Arc;

    #[test]
    fn shaped_ascii_positions_align_with_cell_grid_after_fallback_glyphs() {
        // The macOS windowing platform requires the main thread. Core Text can
        // shape glyphs directly on the test thread.
        #[cfg(target_os = "macos")]
        let text_system = Arc::new(gpui_apple::AppleTextSystem::new());
        #[cfg(not(target_os = "macos"))]
        let text_system = gpui_platform::current_platform(false).text_system();
        let ts = WindowTextSystem::new(Arc::new(TextSystem::new(text_system)));
        let font_size = px(13.5);
        let id = ts.resolve_font(&terminal_font(Flags::empty()));
        let cw = ts.advance(id, font_size, 'M').unwrap().width;

        for sample in [
            "🖼 Image: Cute Cat → /root/.gemini",
            "➜ hello world",
            "❯\u{a0}hello world",
            "⚠ warning text",
            "⏺ agent output",
            "❘ narrow symbol text",
            "中文 hello",
        ] {
            let term = term_with(sample.as_bytes(), 80, 4);
            let (_, glyphs) = plan_draw_runs(term.renderable_content(), false, &[], None, 4);
            for run in &glyphs {
                if run.isolated {
                    continue;
                }
                let shaped = run.shape(font_size, cw, &ts);
                for (i, ch) in run.text.char_indices() {
                    if ch == ' ' {
                        continue;
                    }
                    let rendered_x =
                        f32::from(cw) * run.col as f32 + f32::from(shaped.x_for_index(i));
                    let expected_x = f32::from(cw) * (run.col + i) as f32;
                    assert!(
                        (rendered_x - expected_x).abs() < 0.05,
                        "sample={sample:?} run={:?} char={ch:?} at col {}: rendered={rendered_x:.3} expected={expected_x:.3}",
                        run.text,
                        run.col + i
                    );
                }
            }
        }
    }
}
