//! A swipe belongs to one surface, including the fling after the finger lifts.
use super::*;
use crate::Viewer;
use alacritty_terminal::term::TermMode;
use outpost_terminal_view::keys::{accumulate_scroll_steps, encode_mouse_sequence};

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
enum Target {
    #[default]
    Viewport,
    Mouse,
    Arrows,
}

impl Target {
    fn for_screen(mode: TermMode, tool: Tool, live: bool, zoomed: bool) -> Self {
        if !live || matches!(tool, Tool::Find | Tool::Select) || (zoomed && tool != Tool::Keys) {
            Self::Viewport
        } else if mode.intersects(TermMode::MOUSE_MODE) {
            Self::Mouse
        } else if tool != Tool::Compose
            && mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL)
        {
            // Compose may scroll a mouse-aware app, but never synthesize
            // keystrokes that would edit a remote prompt behind the draft.
            Self::Arrows
        } else {
            Self::Viewport
        }
    }
}

#[derive(Default)]
pub(super) struct Wheel {
    target: Target,
    fraction: f32,
}

impl Wheel {
    fn route(&mut self, e: &ScrollEvent, target: Target) -> Target {
        if e.touch_phase == TouchPhase::Started || e.source == ScrollSource::Pointer {
            if self.target != target || e.touch_phase == TouchPhase::Started {
                self.fraction = 0.;
            }
            self.target = target;
        } else if self.target != target {
            // Reaching the bottom of history mustn't send the rest of a fling
            // to the live application. Likewise if a full-screen app exits.
            self.target = Target::Viewport;
        }
        self.target
    }

    fn report(&mut self, e: &ScrollEvent, grid: Grid, viewer: &Viewer) -> Option<Vec<u8>> {
        let (steps, up) = accumulate_scroll_steps(&mut self.fraction, e.delta, grid.cell.height);
        if steps == 0 {
            return None;
        }
        let sequence = match self.target {
            Target::Viewport => return None,
            Target::Arrows => if up { b"\x1bOA" } else { b"\x1bOB" }.to_vec(),
            Target::Mouse => {
                // A swipe in the padding still belongs to the nearest cell.
                let p = e.position - grid.origin;
                let x = ((p.x / grid.cell.width) as usize + 1).min(viewer.columns());
                let y = ((p.y / grid.cell.height) as usize + 1).min(viewer.rows());
                encode_mouse_sequence(
                    *viewer.term().mode(),
                    if up { 64 } else { 65 },
                    x,
                    y,
                    false,
                    0,
                )?
            }
        };
        Some(sequence.repeat(steps))
    }
}

impl Phone {
    pub(super) fn scroll_terminal(&mut self, e: &ScrollEvent, cx: &mut Context<Self>) {
        let Some(grid) = self.grid else { return };
        let viewer = &self.screen.viewer;
        let target = Target::for_screen(
            *viewer.term().mode(),
            self.tool,
            self.can_type()
                && self.viewport.at_live_end()
                && viewer.term().grid().display_offset() == 0,
            self.zoom.is_zoomed(),
        );
        if self.wheel.route(e, target) == Target::Viewport {
            let delta = e.delta.pixel_delta(grid.cell.height);
            self.viewport
                .pan(-delta.x / grid.cell.width, -delta.y / grid.cell.height);
            if delta.y > px(0.)
                && self.viewport.near_history_start(viewer)
                && let Some(live) = &self.live
            {
                live.load_history(&mut self.screen, self.tool == Tool::Find);
            }
            if delta.y != px(0.) {
                self.show_thumb(cx);
            }
            cx.notify();
        } else if let Some(live) = &self.live
            && let Some(report) = self.wheel.report(e, grid, viewer)
        {
            live.key(report);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Example, Grid, ScrollDelta, ScrollEvent, ScrollSource, Target, Tool, TouchPhase, Viewer,
        Wheel, point, px, size,
    };

    fn swipe(phase: TouchPhase, dy: f32) -> ScrollEvent {
        ScrollEvent {
            source: ScrollSource::Touch,
            position: point(px(31.), px(48.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
            touch_phase: phase,
            ..Default::default()
        }
    }

    #[test]
    fn swipe_respects_the_live_program_and_local_reading_tools() {
        let mut viewer = Example::Compact.open();
        let target = |v: &Viewer, tool, live, zoomed| {
            Target::for_screen(*v.term().mode(), tool, live, zoomed)
        };
        assert_eq!(target(&viewer, Tool::None, true, false), Target::Viewport);
        viewer.output(b"\x1b[?1049h");
        for tool in [Tool::None, Tool::Keys, Tool::Direct] {
            assert_eq!(target(&viewer, tool, true, false), Target::Arrows);
        }
        assert_eq!(
            target(&viewer, Tool::Compose, true, false),
            Target::Viewport
        );
        viewer.output(b"\x1b[?1007l");
        assert_eq!(target(&viewer, Tool::None, true, false), Target::Viewport);
        viewer.output(b"\x1b[?1002h\x1b[?1006h");
        for tool in [Tool::None, Tool::Direct, Tool::Compose, Tool::Keys] {
            assert_eq!(target(&viewer, tool, true, false), Target::Mouse);
            assert_eq!(target(&viewer, tool, false, false), Target::Viewport);
        }
        for tool in [Tool::Find, Tool::Select] {
            assert_eq!(target(&viewer, tool, true, false), Target::Viewport);
        }
        assert_eq!(target(&viewer, Tool::None, true, true), Target::Viewport);
        assert_eq!(target(&viewer, Tool::Keys, true, true), Target::Mouse);
    }

    #[test]
    fn finger_motion_becomes_batched_wheel_reports_at_the_touched_cell() {
        let mut viewer = Example::Compact.open();
        viewer.output(b"\x1b[?1000h\x1b[?1006h");
        let grid = Grid {
            origin: point(px(10.), px(8.)),
            cell: size(px(10.), px(16.)),
            font_size: 12.,
        };
        let mut wheel = Wheel::default();
        let first = swipe(TouchPhase::Started, 7.);
        wheel.route(&first, Target::Mouse);
        assert_eq!(wheel.report(&first, grid, &viewer), None);
        let mut report = |dy| {
            wheel
                .report(&swipe(TouchPhase::Moved, dy), grid, &viewer)
                .unwrap()
        };
        assert_eq!(report(25.), b"\x1b[<64;3;3M".repeat(2));
        assert_eq!(report(-16.), b"\x1b[<65;3;3M");
        viewer.output(b"\x1b[?1006l");
        assert_eq!(
            wheel
                .report(&swipe(TouchPhase::Moved, 16.), grid, &viewer)
                .unwrap(),
            b"\x1b[M\x60##"
        );
        wheel.route(&first, Target::Arrows);
        assert_eq!(
            wheel
                .report(&swipe(TouchPhase::Moved, -32.), grid, &viewer)
                .unwrap(),
            b"\x1bOB\x1bOB"
        );
    }

    #[test]
    fn inertia_never_switches_from_history_to_input() {
        let mut wheel = Wheel::default();
        let start = swipe(TouchPhase::Started, 16.);
        let moved = swipe(TouchPhase::Moved, 16.);
        wheel.route(&start, Target::Viewport);
        assert_eq!(wheel.route(&moved, Target::Mouse), Target::Viewport);
        assert_eq!(wheel.route(&start, Target::Mouse), Target::Mouse);
        assert_eq!(wheel.route(&moved, Target::Arrows), Target::Viewport);
    }
}
