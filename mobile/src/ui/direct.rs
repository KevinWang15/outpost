//! The remote program owns the cursor and the command line.
//! Only the IME's uncommitted (marked) text belongs to the phone.
use super::*;
use outpost_protocol::terminal::paste_input;
use std::ops::Range;

#[derive(Default)]
pub(super) struct TerminalInput {
    pub marked: String,
    selection: Range<usize>,
}

#[derive(Debug, PartialEq)]
enum Edit {
    Local,
    Key(&'static str),
    Text(String),
    Review(String),
}

impl TerminalInput {
    // UIKit won't call deleteBackward at document start. Android's input
    // connection also clamps deletion to the surrounding text. Give each
    // direction one disposable UTF-16 unit. Neither space is ever transmitted.
    fn document(&self) -> String {
        format!(" {} ", self.marked)
    }

    fn len(&self) -> usize {
        self.marked.encode_utf16().count()
    }

    fn caret(&self) -> Range<usize> {
        self.selection.start + 1..self.selection.end + 1
    }

    fn mark(&mut self, text: &str, selection: Option<Range<usize>>) {
        self.marked = text.into();
        let n = self.len();
        let r = selection.unwrap_or(n..n);
        self.selection = r.start.min(n)..r.end.min(n);
    }

    fn replace(&mut self, range: Option<Range<usize>>, text: &str, bracketed: bool) -> Edit {
        if text.is_empty()
            && let Some(range) = range
        {
            if range.is_empty() {
                return Edit::Local;
            }
            if self.marked.is_empty() {
                return Edit::Key(if range.start == 0 {
                    "backspace"
                } else {
                    "delete"
                });
            }
            // Never let a deletion within a composition erase remote input.
            let mut units: Vec<_> = self.marked.encode_utf16().collect();
            let start = range.start.saturating_sub(1).min(units.len());
            units.drain(start..range.end.saturating_sub(1).min(units.len()));
            self.mark(&String::from_utf16_lossy(&units), Some(start..start));
            return Edit::Local;
        }
        *self = Self::default();
        match text {
            "" => Edit::Local,
            "\n" | "\r" => Edit::Key("enter"),
            "\u{8}" | "\u{7f}" => Edit::Key("backspace"),
            _ if text.contains(['\n', '\r']) => paste(text, bracketed),
            _ => Edit::Text(text.into()),
        }
    }
}

fn paste(text: &str, bracketed: bool) -> Edit {
    if !bracketed && text.contains(['\n', '\r']) {
        // An unbracketed newline can execute a command immediately.
        Edit::Review(text.into())
    } else {
        Edit::Text(paste_input(text, bracketed))
    }
}

impl Phone {
    pub(super) fn can_type(&self) -> bool {
        self.page == Page::Terminal && self.live.as_ref().is_some_and(Live::can_send)
    }

    pub(super) fn type_here(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.can_type() {
            self.set_tool(Tool::Direct, w, cx);
        } else if self.page == Page::Preview {
            self.compose(w, cx);
        }
    }

    pub(super) fn paste_terminal(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.can_type() || !self.ime.marked.is_empty() {
            return;
        }
        let Some(session) = self.selected.as_ref().map(|s| s.id.clone()) else {
            return;
        };
        let tool = self.tool;
        let clipboard = cx.read_from_clipboard_async();
        cx.spawn_in(w, async move |this, cx| {
            let result = clipboard.await;
            let _ = this.update_in(cx, |s, w, cx| {
                // A clipboard permission prompt can outlive the active session.
                if s.tool != tool
                    || s.selected.as_ref().map(|v| &v.id) != Some(&session)
                    || !s.can_type()
                {
                    return;
                }
                match result {
                    Ok(Some(item)) => s.paste(item, w, cx),
                    Ok(None) => {}
                    Err(_) => {
                        s.notice =
                            Some("Could not read the clipboard. Try pasting into Compose.".into());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn apply_edit(&mut self, edit: Edit, w: &mut Window, cx: &mut Context<Self>) {
        match edit {
            Edit::Local => {}
            Edit::Key(name) => {
                if let Ok(key) = Keystroke::parse(name) {
                    self.send_key(&key, cx);
                }
            }
            Edit::Text(text) => self.write_terminal(text.into_bytes(), cx),
            Edit::Review(text) => {
                self.draft.update(cx, |edit, cx| {
                    let mut draft = edit.value().to_owned();
                    draft.push_str(&text);
                    edit.set_value(draft, cx);
                });
                self.compose(w, cx);
            }
        }
        cx.notify();
    }
}

impl EntityInputHandler for Phone {
    fn paste(&mut self, item: ClipboardItem, w: &mut Window, cx: &mut Context<Self>) {
        if self.can_type()
            && self.ime.marked.is_empty()
            && let Some(text) = item.text()
        {
            self.apply_edit(paste(&text, self.screen.viewer.bracketed_paste()), w, cx);
        }
    }

    fn text_for_range(
        &mut self,
        r: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let utf: Vec<_> = self.ime.document().encode_utf16().collect();
        let clamped = r.start..r.end.min(utf.len());
        let text = String::from_utf16(utf.get(clamped.clone())?).ok()?;
        *actual = Some(clamped);
        Some(text)
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.ime.len() + 2)
    }

    fn text_input_configuration(
        &mut self,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> TextInputConfiguration {
        TextInputConfiguration {
            autocorrect: false,
            autocapitalize: Autocapitalize::None,
            suggestions: false,
            ..Default::default()
        }
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.ime.caret(),
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        (!self.ime.marked.is_empty()).then(|| 1..self.ime.len() + 1)
    }

    fn unmark_text(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.ime.marked.is_empty() {
            let marked = std::mem::take(&mut self.ime).marked;
            self.replace_text_in_range(None, &marked, w, cx);
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tool == Tool::Direct && self.can_type() {
            let edit = self
                .ime
                .replace(range, text, self.screen.viewer.bracketed_paste());
            self.apply_edit(edit, w, cx);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tool == Tool::Direct && self.can_type() {
            self.ime.mark(text, selection);
            cx.notify();
        }
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let grid = self.grid?;
        let cursor = self.screen.viewer.term().grid().cursor.point;
        Some(Bounds::new(
            grid.origin
                + point(
                    grid.cell.width * cursor.column.0 as f32,
                    grid.cell.height * cursor.line.0 as f32,
                ),
            grid.cell,
        ))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{Edit, TerminalInput, paste};

    #[test]
    fn backspace_reaches_text_entered_elsewhere() {
        let mut ime = TerminalInput::default();
        let mut wire = Vec::new();
        for _ in 0..3 {
            let caret = ime.caret().start;
            let Edit::Key(key) = ime.replace(Some(caret - 1..caret), "", false) else {
                panic!("Backspace was swallowed locally");
            };
            let key = gpui::Keystroke::parse(key).unwrap();
            wire.extend(
                outpost_terminal_view::keys::encode(
                    &key,
                    alacritty_terminal::term::TermMode::empty(),
                )
                .unwrap(),
            );
        }
        assert_eq!(wire, b"\x7f\x7f\x7f");
        assert_eq!(ime.replace(Some(1..2), "", false), Edit::Key("delete"));
        assert_eq!(ime.replace(None, "a", false), Edit::Text("a".into()));
        assert_eq!(ime.replace(None, "\n", true), Edit::Key("enter"));
        assert_eq!(ime.document(), "  ");
    }

    #[test]
    fn editing_preedit_never_sends_partial_input() {
        let mut ime = TerminalInput::default();
        ime.mark("ni🙂", None);
        assert_eq!(ime.caret(), 5..5);
        assert_eq!(ime.replace(Some(3..5), "", false), Edit::Local);
        assert_eq!(ime.marked, "ni");
        assert_eq!(ime.replace(None, "你", false), Edit::Text("你".into()));
        assert_eq!(ime.caret(), 1..1);
        ime.mark("hao", None);
        assert_eq!(ime.replace(None, "", false), Edit::Local);
        assert!(ime.marked.is_empty());
    }

    #[test]
    fn explicit_paste_never_synthesizes_return() {
        assert_eq!(paste("abc", false), Edit::Text("abc".into()));
        assert_eq!(paste("\n", false), Edit::Review("\n".into()));
        assert_eq!(paste("abc\nxyz", false), Edit::Review("abc\nxyz".into()));
        assert_eq!(
            paste("abc\nxyz", true),
            Edit::Text("\x1b[200~abc\rxyz\x1b[201~".into())
        );
    }
}
