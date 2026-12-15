//! Device-pixel-aligned GPUI painting for a terminal measured in logical pixels.
use crate::{BgRun, GlyphRun, Ink, box_glyphs, plan_visible_runs};
use alacritty_terminal::{
    event::EventListener,
    grid::Dimensions,
    term::{Term, cell::Flags},
    vte::ansi::CursorShape,
};
use gpui::*;
use image::{Frame, ImageFormat};
use outpost_vt::{colors, inline_image::ImageTileRun};
use std::sync::Arc;

pub const FAMILY: &str = if cfg!(any(target_os = "macos", target_os = "ios")) {
    "Menlo"
} else if cfg!(windows) {
    "Consolas"
} else if cfg!(target_os = "android") {
    "Droid Sans Mono"
} else if cfg!(target_family = "wasm") {
    "Lilex"
} else {
    "DejaVu Sans Mono"
};

fn terminal_font_features() -> FontFeatures {
    static FEATURES: std::sync::LazyLock<FontFeatures> = std::sync::LazyLock::new(|| {
        FontFeatures(std::sync::Arc::new(vec![
            ("calt".into(), 0),
            ("liga".into(), 0),
            ("clig".into(), 0),
        ]))
    });
    FEATURES.clone()
}

pub fn terminal_font(flags: Flags) -> Font {
    let mut face = font(FAMILY);
    face.features = terminal_font_features();
    if flags.contains(Flags::BOLD) {
        face.weight = FontWeight::BOLD;
    }
    if flags.contains(Flags::ITALIC) {
        face.style = FontStyle::Italic;
    }
    face
}

pub fn cell_size(font_size: f32, ts: &TextSystem) -> Size<Pixels> {
    let id = ts.resolve_font(&terminal_font(Flags::empty()));
    let cw = ts
        .advance(id, px(font_size), 'M')
        .map(|a| a.width)
        .unwrap_or(px(font_size * 0.61));
    size(cw, px((font_size * 1.24).ceil()))
}

#[derive(Clone, Copy)]
pub struct Grid {
    pub cell: Size<Pixels>,
    pub font_size: f32,
    pub origin: Point<Pixels>,
}

impl BgRun {
    fn paint(self, grid: Grid, w: &mut Window) {
        let bounds = box_glyphs::snapped_cell_bounds(
            grid.origin,
            grid.cell,
            self.line,
            self.col,
            self.width,
            w.scale_factor(),
        );
        w.paint_quad(fill(bounds, rgb(self.color)));
    }
}

impl GlyphRun {
    pub fn shape(
        &self,
        font_size: Pixels,
        cell_width: Pixels,
        ts: &WindowTextSystem,
    ) -> ShapedLine {
        let face = terminal_font(self.ink.flags);
        let run =
            TextRun {
                len: self.text.len(),
                font: face,
                color: rgb(self.ink.fg).into(),
                background_color: None,
                underline: self.ink.flags.intersects(Flags::ALL_UNDERLINES).then_some(
                    UnderlineStyle {
                        thickness: px(1.),
                        ..Default::default()
                    },
                ),
                strikethrough: self.ink.flags.contains(Flags::STRIKEOUT).then_some(
                    StrikethroughStyle {
                        thickness: px(1.),
                        ..Default::default()
                    },
                ),
            };
        let force_width = (!self.isolated && self.cells > 1).then_some(cell_width);
        ts.shape_line(self.text.clone().into(), font_size, &[run], force_width)
    }

    fn paint(self, grid: Grid, w: &mut Window, cx: &mut App) {
        if self.isolated && self.width == 1 {
            let mut chars = self.text.chars();
            if let (Some(ch), None) = (chars.next(), chars.next())
                && box_glyphs::paint(
                    ch,
                    grid.origin,
                    grid.cell,
                    self.line,
                    self.col,
                    self.ink.fg,
                    self.ink.flags.intersects(Flags::ALL_UNDERLINES),
                    self.ink.flags.contains(Flags::STRIKEOUT),
                    w,
                )
            {
                return;
            }
        }
        let base = grid.origin
            + point(
                grid.cell.width * self.col as f32,
                grid.cell.height * self.line as f32,
            );
        let line = self.shape(px(grid.font_size), grid.cell.width, w.text_system());
        let _ = line.paint(base, grid.cell.height, TextAlign::Left, None, w, cx);
    }
}

const MAX_PIXELS: u64 = 64 * 1024 * 1024;

/// Decode an image's bytes into the BGRA frame GPUI paints.
pub fn decode(mime: &str, bytes: &[u8]) -> anyhow::Result<(Arc<RenderImage>, f32, f32)> {
    let format = ImageFormat::from_mime_type(mime)
        .ok_or_else(|| anyhow::anyhow!("Unsupported image type."))?;
    let reader = || image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let (width, height) = reader().into_dimensions()?;
    anyhow::ensure!(
        u64::from(width) * u64::from(height) <= MAX_PIXELS,
        "Image is too large."
    );
    let mut pixels = reader().decode()?.into_rgba8();
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Ok((
        Arc::new(RenderImage::new([Frame::new(pixels)])),
        width as f32,
        height as f32,
    ))
}

/// Where an image sits in its cells: scaled to fit, keeping its shape, at the top left.
pub fn fit(width: f32, height: f32, box_width: f32, box_height: f32) -> (f32, f32) {
    let (w, h) = outpost_protocol::osc::fit_image(
        f64::from(width),
        f64::from(height),
        f64::from(box_width),
        f64::from(box_height),
    );
    (w as f32, h as f32)
}

impl Grid {
    pub fn paint_image(
        &self,
        run: ImageTileRun,
        image: &Arc<RenderImage>,
        width: f32,
        height: f32,
        w: &mut Window,
    ) {
        let ImageTileRun {
            row,
            tile,
            start,
            end,
        } = run;
        let grid_origin = self.origin;
        let (cw, ch) = (f32::from(self.cell.width), f32::from(self.cell.height));
        let anchor_y = (row as f32 - tile.row as f32) * ch;
        let (image_bounds, cells) = if let Some(crop) = tile.crop
            && crop.h > 0
            && (crop.y as f32) < height
        {
            let src_y = crop.y as f32;
            let src_h = (crop.h as f32).min(height - src_y);
            let (fw, crop_fh) = fit(width, src_h, tile.cols as f32 * cw, tile.rows as f32 * ch);
            let scale = crop_fh / src_h;
            let full_fh = height * scale;
            let image_bounds = Bounds::new(
                grid_origin + point(px(tile.left as f32 * cw), px(anchor_y - src_y * scale)),
                size(px(fw), px(full_fh)),
            );
            let row_top = row as f32 * ch;
            let clip_top = row_top.max(anchor_y);
            let clip_bottom = (row_top + ch).min(anchor_y + crop_fh);
            if clip_bottom <= clip_top {
                return;
            }
            let cells = Bounds::new(
                grid_origin + point(px(start as f32 * cw), px(clip_top)),
                size(px((end - start) as f32 * cw), px(clip_bottom - clip_top)),
            );
            (image_bounds, cells)
        } else {
            let (fw, fh) = fit(width, height, tile.cols as f32 * cw, tile.rows as f32 * ch);
            let image_bounds = Bounds::new(
                grid_origin + point(px(tile.left as f32 * cw), px(anchor_y)),
                size(px(fw), px(fh)),
            );
            let cells = Bounds::new(
                grid_origin + point(px(start as f32 * cw), px(row as f32 * ch)),
                size(px((end - start) as f32 * cw), px(ch)),
            );
            (image_bounds, cells)
        };
        let _ = w.paint_image(
            cells,
            image_bounds,
            Corners::default(),
            image.clone(),
            0,
            false,
        );
    }

    pub fn paint_cells<E: EventListener>(
        &self,
        term: &Term<E>,
        focused: bool,
        highlights: crate::Highlights<'_>,
        w: &mut Window,
        cx: &mut App,
    ) {
        let mask = w.content_mask().bounds;
        // Retain adjacent cells for glyph overhang and subpixel positioning.
        let first = |offset: Pixels, step: Pixels| ((offset / step).floor() - 1.).max(0.);
        let last = |offset: Pixels, step: Pixels| ((offset / step).ceil() + 1.).max(0.);
        let top = first(mask.top() - self.origin.y, self.cell.height) as i32;
        let bottom = last(mask.bottom() - self.origin.y, self.cell.height) as i32;
        let left = first(mask.left() - self.origin.x, self.cell.width) as usize;
        let right = last(mask.right() - self.origin.x, self.cell.width) as usize;
        let (bgs, glyphs) = plan_visible_runs(
            term.renderable_content(),
            focused,
            highlights,
            top..bottom.min(term.screen_lines() as i32),
            left..right,
        );
        for bg in bgs {
            bg.paint(*self, w);
        }
        for glyph in glyphs {
            glyph.paint(*self, w, cx);
        }
    }

    /// Paint last, so a beam, underline or IME preedit can sit on top of an image.
    pub fn paint_cursor<E: EventListener>(
        &self,
        term: &Term<E>,
        focused: bool,
        marked: &str,
        w: &mut Window,
        cx: &mut App,
    ) {
        let grid_origin = self.origin;
        let view = term.renderable_content();
        let cursor = view.cursor.point;
        let cursor_shape = view.cursor.shape;
        let cursor_row = cursor.line.0 + view.display_offset as i32;
        let cursor_origin = grid_origin
            + point(
                self.cell.width * cursor.column.0 as f32,
                self.cell.height * cursor_row as f32,
            );
        if cursor_row >= 0 && (cursor_row as usize) < term.screen_lines() {
            if cursor_shape != CursorShape::Hidden {
                let cursor_cells = if cursor.line.0 >= -(term.history_size() as i32)
                    && cursor.line.0 < term.screen_lines() as i32
                    && cursor.column.0 < term.columns()
                    && term.grid()[cursor].flags.contains(Flags::WIDE_CHAR)
                {
                    2
                } else {
                    1
                };
                let cursor_bounds = box_glyphs::snapped_cell_bounds(
                    grid_origin,
                    self.cell,
                    cursor_row,
                    cursor.column.0,
                    cursor_cells,
                    w.scale_factor(),
                );
                let overlay = match cursor_shape {
                    CursorShape::Beam => Some(Bounds::new(
                        cursor_bounds.origin,
                        size(px(2.), cursor_bounds.size.height),
                    )),
                    CursorShape::Underline => Some(Bounds::new(
                        point(cursor_bounds.left(), cursor_bounds.bottom() - px(2.)),
                        size(cursor_bounds.size.width, px(2.)),
                    )),
                    _ if !focused => Some(Bounds::new(
                        point(cursor_bounds.left(), cursor_bounds.bottom() - px(1.)),
                        size(cursor_bounds.size.width, px(1.)),
                    )),
                    _ => None,
                };
                if let Some(bounds) = overlay {
                    w.paint_quad(fill(bounds, rgb(colors::FG)));
                }
            }
            if !marked.is_empty() {
                let marked_run = GlyphRun {
                    line: cursor_row,
                    col: cursor.column.0,
                    width: marked.chars().count(),
                    cells: 1,
                    isolated: true,
                    ink: Ink {
                        fg: colors::FG,
                        flags: Flags::UNDERLINE,
                    },
                    text: marked.to_owned(),
                };
                let line = marked_run.shape(px(self.font_size), self.cell.width, w.text_system());
                w.paint_quad(fill(
                    Bounds::new(
                        cursor_origin,
                        size(line.width().max(self.cell.width), self.cell.height),
                    ),
                    rgb(colors::BG),
                ));
                let _ = line.paint(
                    cursor_origin,
                    self.cell.height,
                    TextAlign::Left,
                    None,
                    w,
                    cx,
                );
            }
        }
    }
}
