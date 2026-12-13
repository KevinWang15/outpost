//! Only control attachments enter the selection order. A follower can receive
//! output and write input for its whole lifetime without ever owning the grid.
use outpost_protocol::terminal::{valid_terminal_size, TerminalAttachment};

type Size = (u16, u16);

struct Control {
    id: u64,
    size: Size,
    active: bool,
}

/// Most recently attached or focused control last. Each operation returns the
/// size to apply to the shared PTY, or None to leave its current grid alone.
#[derive(Default)]
pub(super) struct Layout {
    controls: Vec<Control>,
    owner: Option<u64>,
}

impl Layout {
    pub fn attach(&mut self, id: u64, attachment: TerminalAttachment) -> Option<Size> {
        let TerminalAttachment::Control { cols, rows } = attachment else { return None };
        let size = (cols, rows);
        self.controls.push(Control { id, size, active: false });
        if self.owner.is_some() {
            return None;
        }
        self.owner = Some(id);
        Some(size)
    }

    pub fn resize(&mut self, id: u64, cols: u16, rows: u16) -> Option<Size> {
        if !valid_terminal_size(cols, rows) {
            return None;
        }
        let control = self.controls.iter_mut().find(|c| c.id == id)?;
        control.size = (cols, rows);
        (self.owner == Some(id)).then_some(control.size)
    }

    pub fn focus(&mut self, id: u64, active: bool) -> Option<Size> {
        let index = self.controls.iter().position(|c| c.id == id)?;
        self.controls[index].active = active;
        if active {
            let control = self.controls.remove(index);
            let size = control.size;
            self.controls.push(control);
            self.owner = Some(id);
            return Some(size);
        }
        if self.owner != Some(id) {
            return None;
        }
        // Keep the last owner while all control windows are inactive.
        let next = self.controls.iter().rev().find(|c| c.active)?;
        self.owner = Some(next.id);
        Some(next.size)
    }

    fn preferred(&self) -> Option<&Control> {
        self.controls.iter().rev().find(|c| c.active).or_else(|| self.controls.last())
    }

    pub fn signal_target(&self) -> Option<u64> {
        self.preferred().map(|c| c.id)
    }

    pub fn detach(&mut self, id: u64) -> Option<Size> {
        self.controls.retain(|c| c.id != id);
        if self.owner != Some(id) {
            return None;
        }
        let next = self.preferred().map(|c| (c.id, c.size));
        self.owner = next.map(|(id, _)| id);
        next.map(|(_, size)| size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use TerminalAttachment::{Control, Follow};

    #[test]
    fn followers_cannot_claim_control_or_inherit_it() {
        let mut layout = Layout::default();
        assert_eq!(layout.attach(1, Follow), None);
        assert_eq!(layout.focus(1, true), None);
        assert_eq!(layout.resize(1, 53, 15), None);
        assert_eq!(layout.attach(2, Control { cols: 117, rows: 31 }), Some((117, 31)));
        assert_eq!(layout.attach(3, Follow), None);
        assert_eq!(layout.resize(3, 53, 15), None);
        assert_eq!(layout.focus(3, true), None);
        assert_eq!(layout.resize(2, 121, 34), Some((121, 34)));
        assert_eq!(layout.detach(2), None);
        assert_eq!(layout.signal_target(), None);
        assert_eq!(layout.focus(1, true), None);
        assert_eq!(layout.resize(1, 42, 24), None);
        assert_eq!(layout.attach(4, Control { cols: 90, rows: 30 }), Some((90, 30)));
    }

    #[test]
    fn controls_restore_their_last_valid_size_on_focus_and_handoff() {
        let mut layout = Layout::default();
        layout.attach(1, Control { cols: 90, rows: 24 });
        layout.focus(1, true);
        assert_eq!(layout.attach(2, Control { cols: 120, rows: 40 }), None);
        assert_eq!(layout.resize(2, 100, 30), None);
        assert_eq!(layout.resize(2, 0, 0), None);
        assert_eq!(layout.focus(2, true), Some((100, 30)));
        assert_eq!(layout.focus(2, false), Some((90, 24)));
        assert_eq!(layout.signal_target(), Some(1));
        assert_eq!(layout.detach(1), Some((100, 30)));
        assert_eq!(layout.detach(2), None);
    }
}
