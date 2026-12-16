//! Terminal hit testing in grid coordinates. Inspection never writes to the PTY.
use super::*;
use crate::inspection::Inspection;
use alacritty_terminal::{
    grid::Dimensions,
    index::{Column, Line, Point as Cell},
};
use web_time::Instant;

#[derive(Default)]
pub(super) struct Reading {
    bounds: Bounds<Pixels>,
    thumb: Option<Bounds<Pixels>>,
    until: Option<Instant>,
    timer: Option<Task<()>>,
    drag: Option<Drag>,
    edge_pending: bool,
    pub url: Option<String>,
}
enum Drag {
    Scroll(Pixels),
    Select {
        anchor: Cell,
        offset: Point<Pixels>,
        finger: Point<Pixels>,
        edge: mobile::EdgeAutoScroll,
    },
}
impl Phone {
    pub(super) fn show_thumb(&mut self, cx: &mut Context<Self>) {
        self.reading.until = Some(Instant::now() + Duration::from_millis(1200));
        if self.reading.timer.is_some() {
            return;
        }
        self.reading.timer = Some(cx.spawn(async move |this, cx| {
            loop {
                let Some(delay) = this
                    .update(cx, |s, cx| {
                        let delay = s.reading.until?.checked_duration_since(Instant::now());
                        if delay.is_none() {
                            s.reading.timer = None;
                            s.reading.until = None;
                            cx.notify()
                        }
                        delay
                    })
                    .ok()
                    .flatten()
                else {
                    return;
                };
                cx.background_executor().timer(delay).await;
            }
        }));
    }

    pub(super) fn cell_at(&self, pos: Point<Pixels>) -> Option<Cell> {
        let grid = self.grid?;
        let viewer = &self.screen.viewer;
        let p = pos - grid.origin;
        let row = (p.y / grid.cell.height)
            .floor()
            .clamp(0., viewer.rows() as f32 - 1.) as i32;
        let column = (p.x / grid.cell.width)
            .floor()
            .clamp(0., viewer.columns() as f32 - 1.) as usize;
        Some(Cell::new(
            Line(row - viewer.term().grid().display_offset() as i32),
            Column(column),
        ))
    }

    fn handle(&self, cell: Cell, end: bool) -> Point<Pixels> {
        let g = self.grid.unwrap();
        let line = cell.line.0 + self.screen.viewer.term().grid().display_offset() as i32;
        g.origin
            + point(
                g.cell.width * (cell.column.0 + usize::from(end)) as f32,
                g.cell.height * (line + i32::from(end)) as f32 + px(if end { 5. } else { -5. }),
            )
    }

    pub(super) fn paint_reading(
        &mut self,
        b: Bounds<Pixels>,
        rows: f32,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reading.bounds = b;
        let v = &self.screen.viewer;
        let history = v.history_size() as f32;
        let total = history + v.rows() as f32;
        self.reading.thumb = None;
        if history > 0. && b.size.height > px(64.) {
            let h = (b.size.height * (rows / total)).clamp(px(32.), b.size.height * 0.8);
            let t = 1. - v.term().grid().display_offset() as f32 / history;
            let thumb = Bounds::new(
                point(b.right() - px(6.), b.top() + (b.size.height - h) * t),
                size(px(4.), h),
            );
            self.reading.thumb = Some(thumb);
            if self.reading.until.is_some() || matches!(self.reading.drag, Some(Drag::Scroll(_))) {
                w.paint_quad(fill(thumb, rgba(0xffffff99)).corner_radii(px(2.)));
            }
        }
        if self.tool != Tool::Select {
            return;
        }
        if let Some(range) = self.inspection.current() {
            let color = cx.theme().caret.unwrap_or(cx.theme().primary);
            for (cell, end) in [(*range.start(), false), (*range.end(), true)] {
                let p = self.handle(cell, end);
                let h = self.grid.unwrap().cell.height;
                let y = if end { p.y - px(5.) - h } else { p.y + px(5.) };
                if y + h < b.top() || y > b.bottom() || p.x < b.left() || p.x > b.right() {
                    continue;
                }
                w.paint_quad(fill(
                    Bounds::new(point(p.x - px(1.), y), size(px(2.), h)),
                    color,
                ));
                w.paint_quad(
                    fill(
                        Bounds::new(p - point(px(5.), px(5.)), size(px(10.), px(10.))),
                        color,
                    )
                    .corner_radii(px(5.)),
                );
            }
        }
    }

    fn move_selection(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(Drag::Select {
            anchor,
            offset,
            finger,
            edge,
        }) = &mut self.reading.drag
        else {
            return;
        };
        let Some(grid) = self.grid else { return };
        let (at, anchor) = (*finger + *offset, *anchor);
        let b = self.reading.bounds;
        let dy = edge.step(b.top(), b.bottom(), at.y, cx.background_executor().now());
        let v = &self.screen.viewer;
        let top = v.term().grid().display_offset();
        if (dy < px(0.) && top < v.history_size()) || (dy > px(0.) && top > 0) {
            self.viewport.pan(0., dy / grid.cell.height);
            if !self.reading.edge_pending {
                self.reading.edge_pending = true;
                cx.on_next_frame(w, |s, w, cx| {
                    s.reading.edge_pending = false;
                    s.move_selection(w, cx)
                });
            }
        }
        if let Some(cell) = self.cell_at(at) {
            self.inspection.extend(anchor, cell);
            self.reading.url = None;
            cx.notify()
        }
    }
    fn start_drag(&mut self, at: Point<Pixels>) -> bool {
        if self.grid.is_none() {
            return false;
        }
        if self.tool == Tool::Select
            && let Some(range) = self.inspection.current()
        {
            for (cell, anchor, end) in [
                (*range.start(), *range.end(), false),
                (*range.end(), *range.start(), true),
            ] {
                let p = self.handle(cell, end);
                if (at - p).magnitude() < 22. {
                    let delta = self.grid.unwrap().cell;
                    let sign = if end { -1. } else { 1. };
                    let offset = p - at
                        + point(
                            delta.width * (0.5 * sign),
                            (delta.height * 0.5 + px(5.)) * sign,
                        );
                    self.reading.drag = Some(Drag::Select {
                        anchor,
                        offset,
                        finger: at,
                        edge: Default::default(),
                    });
                    return true;
                }
            }
        }
        if self.reading.until.is_some()
            && let Some(t) = self.reading.thumb
            && (at.x - t.left()).abs() < px(17.)
            && at.y >= t.top() - px(10.)
            && at.y <= t.bottom() + px(10.)
        {
            self.reading.drag = Some(Drag::Scroll(at.y - t.top()));
            return true;
        }
        false
    }
    fn drag_reading(
        &mut self,
        at: Point<Pixels>,
        phase: TouchPhase,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(phase, TouchPhase::Cancelled | TouchPhase::Ended) {
            self.reading.drag = None;
        } else {
            match &mut self.reading.drag {
                Some(Drag::Scroll(offset)) => {
                    if let Some(t) = self.reading.thumb {
                        let b = self.reading.bounds;
                        let ratio = ((at.y - b.top() - *offset) / (b.size.height - t.size.height))
                            .clamp(0., 1.);
                        self.viewport
                            .scrub(self.screen.viewer.history_size(), ratio);
                        self.show_thumb(cx);
                        if ratio < 0.08
                            && let Some(live) = &self.live
                        {
                            live.load_history(&mut self.screen, false)
                        }
                    }
                }
                Some(Drag::Select { finger, .. }) => {
                    *finger = at;
                    self.move_selection(w, cx)
                }
                None => {}
            }
        }
        cx.notify()
    }

    pub(super) fn reading_events(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let owner = cx.entity();
        canvas(
            |b, w, _| w.insert_hitbox(b, HitboxBehavior::Normal),
            move |_, hit, w, _| {
                let held = owner.clone();
                let target = hit.clone();
                w.on_mouse_event(move |e: &LongPressEvent, phase, w, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    if e.phase == TouchPhase::Started {
                        let s = held.read(cx);
                        if w.default_prevented()
                            || !target.is_hovered_at(e.position, w)
                            || s.grid.is_none()
                            || !matches!(s.tool, Tool::None | Tool::Select | Tool::Direct)
                        {
                            return;
                        }
                        w.capture_long_press(&held);
                        w.haptic_feedback(HapticFeedback::LongPress);
                        held.update(cx, |s, cx| {
                            let Some(at) = s.cell_at(e.position) else {
                                return;
                            };
                            s.set_tool(Tool::Select, w, cx);
                            s.inspection = Inspection::default();
                            let v = &s.screen.viewer;
                            s.inspection.select(
                                v,
                                at.column.0,
                                at.line.0 + v.term().grid().display_offset() as i32,
                            );
                            s.reading.url = Inspection::link(v, at);
                        });
                    } else if w.has_long_press_capture(&held) {
                        held.update(cx, |s, cx| {
                            if e.phase == TouchPhase::Moved
                                && s.reading.drag.is_none()
                                && let Some(r) = s.inspection.current()
                            {
                                let anchor = if e.position.x < e.start_position.x {
                                    *r.end()
                                } else {
                                    *r.start()
                                };
                                s.reading.drag = Some(Drag::Select {
                                    anchor,
                                    offset: Point::default(),
                                    finger: e.position,
                                    edge: Default::default(),
                                });
                            }
                            s.drag_reading(e.position, e.phase, w, cx);
                        });
                    } else {
                        return;
                    }
                    w.prevent_default();
                    cx.stop_propagation();
                });
                w.on_mouse_event(move |e: &TouchDragEvent, phase, w, cx| {
                    if phase != DispatchPhase::Bubble || w.default_prevented() {
                        return;
                    }
                    if e.phase == TouchPhase::Started {
                        if !hit.is_hovered_at(e.position, w)
                            || !owner.update(cx, |s, _| s.start_drag(e.position))
                        {
                            return;
                        }
                    } else if owner.read(cx).reading.drag.is_some() {
                        owner.update(cx, |s, cx| s.drag_reading(e.position, e.phase, w, cx));
                    } else {
                        return;
                    }
                    w.prevent_default();
                    cx.stop_propagation();
                });
            },
        )
        .absolute()
        .inset_0()
        .size_full()
    }

    pub(super) fn reading_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let r = self.inspection.current()?;
        if self.tool != Tool::Select || self.grid.is_none() {
            return None;
        }
        let b = self.reading.bounds;
        let dragging = matches!(self.reading.drag, Some(Drag::Select { .. }));
        let mut bar = div()
            .flex()
            .items_center()
            .bg(rgb(TEXT))
            .text_color(rgb(BLACK))
            .rounded(px(12.))
            .h(px(42.))
            .px(px(10.))
            .shadow_md()
            .occlude();
        let mut p = self.handle(*r.start(), false);
        if let Some(Drag::Select { anchor, .. }) = &self.reading.drag {
            let end = anchor == r.start();
            let at = if end { *r.end() } else { *r.start() };
            p = self.handle(at, end);
            let t = self.screen.viewer.term();
            let col = at.column.0 + usize::from(end);
            let part = |start: usize, end: usize| {
                if end > start {
                    t.bounds_to_string(
                        Cell::new(at.line, Column(start)),
                        Cell::new(at.line, Column(end - 1)),
                    )
                } else {
                    String::new()
                }
            };
            bar = bar
                .font_family(FAMILY)
                .text_size(px(18.))
                .child(part(col.saturating_sub(4), col))
                .child(
                    div()
                        .w(px(2.))
                        .h(px(22.))
                        .bg(cx.theme().caret.unwrap_or(cx.theme().primary)),
                )
                .child(part(col, (col + 4).min(t.columns())));
        } else {
            let link = self.reading.url.clone();
            let copy_link = link.clone();
            bar = bar.text_size(px(14.)).child(
                div()
                    .id("copy-float")
                    .p(px(9.))
                    .child(if link.is_some() { "Copy link" } else { "Copy" })
                    .on_click(cx.listener(move |s, _, w, cx| {
                        let text = copy_link
                            .clone()
                            .unwrap_or_else(|| s.inspection.text(&s.screen.viewer));
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        s.set_tool(Tool::None, w, cx)
                    })),
            );
            if let Some(url) = link {
                bar = bar.child(div().id("open-float").p(px(9.)).child("Open").on_click(
                    cx.listener(move |s, _, w, cx| {
                        if let Some(platform) = s.platform {
                            (platform.open)(&url, cx);
                        } else {
                            cx.open_url(&url);
                        }
                        s.set_tool(Tool::None, w, cx);
                    }),
                ))
            }
        }
        if !dragging && (p.y < b.top() - px(6.) || p.y > b.bottom()) {
            return None;
        }
        let x = (p.x - px(62.))
            .max(b.left())
            .min((b.right() - px(160.)).max(b.left()));
        let y = if p.y < b.top() + px(50.) {
            p.y + px(38.)
        } else {
            p.y - px(if dragging { 80. } else { 53. })
        };
        Some(
            deferred(
                anchored()
                    .position(point(
                        x,
                        y.max(b.top()).min((b.bottom() - px(42.)).max(b.top())),
                    ))
                    .child(bar),
            )
            .priority(6)
            .into_any_element(),
        )
    }
}
