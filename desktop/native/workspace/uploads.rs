//! Files dropped on an Outpost session: a menu to paste their paths on this computer, or
//! to upload them to the session's machine and paste the paths there, and the upload's
//! progress in the pane, with Cancel. Local terminals paste the paths straight away.

use super::*;
use crate::terminal::{ConnectionState, UploadProgress};
use std::path::PathBuf;

/// The largest file an upload takes, as the machine enforces it (`maxUploadBytes`).
const MAX_UPLOAD_BYTES: u64 = 512 * 1024 * 1024;

fn file_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// The dropped files' total size, or why they cannot be uploaded.
pub(super) fn upload_size(paths: &[PathBuf]) -> Result<u64, String> {
    let mut total = 0;
    for path in paths {
        let name = file_name(path);
        let meta = std::fs::metadata(path).map_err(|_| format!("{name} cannot be read."))?;
        if meta.is_dir() {
            return Err("Folders cannot be uploaded, only files.".into());
        }
        if meta.len() > MAX_UPLOAD_BYTES {
            return Err(format!("{name} is larger than 512 MiB."));
        }
        total += meta.len();
    }
    Ok(total)
}

impl Workspace {
    pub(super) fn dropped_menu_overlay(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let target = match self.overlay {
            Some(OverlayMenu::Dropped(id, position)) if self.panes.contains_key(&id) => {
                Some((id, position))
            }
            _ => None,
        };
        let mut menu = popup_menu("dropped-menu", target.map(|(_, position)| position))
            .min_width(px(300.))
            .on_close(cx.listener(|s, _, _, cx| {
                if matches!(s.overlay, Some(OverlayMenu::Dropped(..))) {
                    s.overlay = None;
                    s.dropped.clear();
                    cx.notify();
                }
            }));
        let Some((id, _)) = target else {
            return menu;
        };
        let pane = self.panes[&id].read(cx);
        let count = self.dropped.len();
        let machine = picker::split_session_title(&pane.title)
            .1
            .map(str::to_owned)
            .unwrap_or_else(|| "the machine".into());
        let size = upload_size(&self.dropped).and_then(|total| {
            if pane.upload.is_some() {
                Err("An upload is already running in this terminal.".into())
            } else if pane.connection != ConnectionState::Connected {
                Err("Connect the session to upload files.".into())
            } else {
                Ok(total)
            }
        });
        menu = menu.entry(MenuEntry::item_with_icon(
            if count > 1 {
                "Paste the paths on this computer"
            } else {
                "Paste the path on this computer"
            },
            LucideIcon::ClipboardPaste,
            cx.listener(move |s, _, w, cx| s.paste_dropped(id, w, cx)),
        ));
        let upload = MenuEntry::item_with_icon(
            if count > 1 {
                format!("Upload {count} files to {machine} and paste their paths")
            } else {
                format!("Upload to {machine} and paste its path")
            },
            LucideIcon::Upload,
            cx.listener(move |s, _, w, cx| s.upload_dropped(id, w, cx)),
        );
        match size {
            Ok(total) => menu.entry(upload.with_shortcut(files::size_label(total))),
            Err(reason) => menu
                .entry(upload.with_disabled(true))
                .entry(MenuEntry::Label(reason.into())),
        }
    }

    pub(super) fn paste_dropped(&mut self, id: Id, w: &mut Window, cx: &mut Context<Self>) {
        let paths = std::mem::take(&mut self.dropped);
        self.overlay = None;
        if let Some(p) = self.panes.get(&id) {
            p.update(cx, |p, cx| {
                p.paste_local_paths(&paths, cx);
                p.focus_terminal(w, cx);
            });
        }
        cx.notify();
    }

    pub(super) fn upload_dropped(&mut self, id: Id, w: &mut Window, cx: &mut Context<Self>) {
        let paths = std::mem::take(&mut self.dropped);
        self.overlay = None;
        let Some(p) = self.panes.get(&id) else {
            return;
        };
        let total = upload_size(&paths).unwrap_or(0);
        let files: Vec<String> = paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        p.update(cx, |p, cx| {
            // Shown at once; the session service reports how far it got from here.
            p.upload = Some(UploadProgress {
                name: paths
                    .first()
                    .map(|path| file_name(path))
                    .unwrap_or_default(),
                index: 0,
                count: paths.len(),
                sent: 0,
                total,
            });
            p.command("upload", json!({ "files": files }));
            p.focus_terminal(w, cx);
            cx.notify();
        });
        cx.notify();
    }

    /// Stop the pane's upload; the session service deletes what it stored and clears the progress.
    pub(super) fn cancel_upload(&self, id: Id, cx: &App) {
        if let Some(p) = self.panes.get(&id) {
            p.read(cx).command("cancelUpload", json!({}));
        }
    }

    /// How far the upload is, in the pane's corner; the terminal stays usable.
    pub(super) fn upload_chip(
        &self,
        id: Id,
        upload: &UploadProgress,
        cx: &Context<Self>,
    ) -> AnyElement {
        let fraction = if upload.total == 0 {
            1.
        } else {
            (upload.sent as f32 / upload.total as f32).clamp(0., 1.)
        };
        let title = if upload.count > 1 {
            format!(
                "Uploading {} · {} of {}",
                upload.name,
                upload.index + 1,
                upload.count
            )
        } else {
            format!("Uploading {}", upload.name)
        };
        let detail = format!(
            "{} of {}",
            files::size_label(upload.sent),
            files::size_label(upload.total)
        );
        div()
            .id(("upload-chip", id))
            .absolute()
            .left(px(14.))
            .bottom(px(14.))
            .w(px(300.))
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .p(px(10.))
            .rounded(px(8.))
            .bg(rgba(0x161618ee))
            .border_1()
            .border_color(rgba(0xffffff22))
            .shadow_lg()
            .child(
                row()
                    .gap(px(9.))
                    .items_center()
                    .child(
                        lucide_icon(LucideIcon::Upload)
                            .size(px(15.))
                            .flex_none()
                            .text_color(rgb(0x8ab4ff)),
                    )
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(text(title, 12.5, TEXT).truncate())
                            .child(text(detail, 11.5, MUTED)),
                    )
                    .child(
                        panes::header_button(
                            ("upload-cancel", id),
                            LucideIcon::X,
                            "Cancel upload",
                            true,
                            cx.listener(move |s, _, _, cx| s.cancel_upload(id, cx)),
                        )
                        .flex_none(),
                    ),
            )
            .child(
                div()
                    .mt(px(9.))
                    .h(px(3.))
                    .w_full()
                    .rounded_full()
                    .bg(rgb(0x2a2a2a))
                    .child(
                        div()
                            .h_full()
                            .w(relative(fraction))
                            .rounded_full()
                            .bg(rgb(0x3b82f6)),
                    ),
            )
            .into_any_element()
    }
}
