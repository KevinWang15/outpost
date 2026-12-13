//! Session files from the current pane. HTML is displayed as inert text.
//! Limit text layout independently from the protocol's download limits.
use super::{controls::*, *};
use outpost_protocol::files::{
    PreviewKind, SessionFile, SessionFileSource, preview_kind, preview_limit,
};
use serde_json::Value;

#[derive(Default)]
pub(super) struct Browser {
    pub(super) generation: u64,
    pub(super) list: Option<Vec<SessionFile>>,
    current: Option<SessionFile>,
    preview: Option<Preview>,
    remove: Vec<SessionFile>,
    zoom: f32,
    pub(super) task: Option<Task<()>>,
    pub(super) progress: Option<String>,
    pub(super) cancellable: bool,
}
enum Preview {
    Image(Bitmap),
    Text(String),
    Info(String),
}

impl Browser {
    pub fn transferring(&self) -> bool {
        self.task.is_some()
    }
    pub fn back(&mut self) -> bool {
        if !self.remove.is_empty() {
            self.remove.clear();
            return true;
        }
        self.preview = None;
        self.current.take().is_some()
    }
    fn viewing(&self, id: &str) -> bool {
        self.current.as_ref().is_some_and(|f| f.id == id)
    }
}
fn size_label(n: u64) -> String {
    match n {
        0..1024 => format!("{n} B"),
        1024..1048576 => format!("{:.1} KB", n as f64 / 1024.),
        _ => format!("{:.1} MB", n as f64 / 1048576.),
    }
}
fn source(file: &SessionFile) -> &'static str {
    match file.source {
        SessionFileSource::Published => "Published",
        SessionFileSource::Received => "Received",
        SessionFileSource::Uploaded => "Uploaded",
    }
}
impl Phone {
    pub(super) fn open_files(&mut self, cx: &mut Context<Self>) {
        self.files = Browser::default();
        self.page = Page::Files;
        if let Some(live) = &self.live {
            live.files();
        }
        cx.notify();
    }
    pub(super) fn file_event(&mut self, v: &Value) {
        let files = &mut self.files;
        match v["event"].as_str() {
            Some("connection") => {
                files.generation = files.generation.wrapping_add(1);
                if self.page == Page::Files
                    && v["state"]["kind"] == "connected"
                    && let Some(live) = &self.live
                {
                    live.files();
                }
            }
            Some("filesChanged") if self.page == Page::Files => {
                if let Some(live) = &self.live {
                    live.files();
                }
            }
            Some("files") if self.page == Page::Files => {
                if let Ok(items) = serde_json::from_value::<Vec<SessionFile>>(v["files"].clone())
                    && items.iter().all(|f| f.validate().is_ok())
                {
                    if files.current.as_ref().is_some_and(|f| !items.contains(f)) {
                        files.current = None;
                        files.preview = None;
                    }
                    files.list = Some(items);
                }
            }
            Some("upload") if files.transferring() && v["done"] != true => {
                let sent = v["sent"].as_u64().unwrap_or_default();
                let total = v["total"].as_u64().unwrap_or_default();
                files.cancellable = true;
                files.progress = Some(format!(
                    "Uploading {} of {}",
                    size_label(sent),
                    size_label(total)
                ));
            }
            Some("previewFailed") if v["id"].as_str().is_some_and(|id| files.viewing(id)) => {
                files.preview = Some(Preview::Info(
                    v["message"]
                        .as_str()
                        .unwrap_or("Preview unavailable.")
                        .to_owned(),
                ));
            }
            Some("commandFailed") if self.page == Page::Files => {
                self.notice = v["message"].as_str().map(str::to_owned);
            }
            _ => {}
        }
    }

    pub(super) fn preview_ready(
        &mut self,
        id: String,
        kind: PreviewKind,
        mime: String,
        data: impl AsRef<[u8]> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if !self.files.viewing(&id) {
            return;
        }
        let key = self.selected.as_ref().map(|s| s.id.clone());
        let generation = self.files.generation;
        cx.spawn(async move |this, cx| {
            let preview = cx
                .background_executor()
                .spawn(async move {
                    let bytes = data.as_ref();
                    if kind == PreviewKind::Image {
                        decode(&mime, bytes)
                            .map(Preview::Image)
                            .unwrap_or_else(|_| {
                                Preview::Info("Couldn’t display this image.".into())
                            })
                    } else {
                        match std::str::from_utf8(bytes) {
                            Ok(s) if !s.contains('\0') => {
                                let text = if s.len() > 65536 {
                                    format!(
                                        "{}\n\n… Download for the full file.",
                                        &s[..s.floor_char_boundary(65536)]
                                    )
                                } else {
                                    s.to_owned()
                                };
                                Preview::Text(text)
                            }
                            _ => Preview::Info("Download to view this file.".into()),
                        }
                    }
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                if s.files.viewing(&id)
                    && generation == s.files.generation
                    && key.as_ref() == s.selected.as_ref().map(|c| &c.id)
                {
                    s.files.preview = Some(preview);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn view_file(&mut self, file: SessionFile, cx: &mut Context<Self>) {
        self.notice = None;
        self.files.zoom = 1.;
        self.files.preview = match preview_kind(&file.name, file.media_type) {
            Some(kind) if kind != PreviewKind::Pdf && file.size <= preview_limit(kind) => {
                if let Some(live) = &self.live {
                    live.preview(&file);
                }
                None
            }
            _ => Some(Preview::Info(
                "Download to open this file on your device.".into(),
            )),
        };
        self.files.current = Some(file);
        cx.notify();
    }

    pub(super) fn file_view(&self, w: &Window, cx: &mut Context<Self>) -> Div {
        let files = &self.files;
        let picker = self.platform.is_some_and(|p| p.document.is_some());
        let panel = self.panel("Session files", Self::close_panel, cx);
        if let Some(progress) = files.progress.clone() {
            return panel.child(div().px(px(18.)).child(section(progress)).when(
                files.cancellable,
                |d| {
                    d.child(group().child(
                        row("cancel-upload", LucideIcon::X, "Cancel upload").on_click(cx.listener(
                            |s, _, _, _| {
                                if let Some(live) = &s.live {
                                    live.cancel_upload()
                                }
                            },
                        )),
                    ))
                },
            ));
        }
        if !files.remove.is_empty() {
            let what = match files.remove.as_slice() {
                [one] => one.name.clone(),
                many => format!("{} files", many.len()),
            };
            return panel.child(scroll(
                "confirm-remove",
                div()
                    .child(section(format!("Remove {what}?")))
                    .child(hint(
                        "This deletes the stored files for all viewers of this session.",
                    ))
                    .child(action("delete-files", "Remove", true).mt(px(20.)).on_click(
                        cx.listener(|s, _, _, cx| {
                            let files = std::mem::take(&mut s.files.remove);
                            if let Some(live) = &s.live {
                                live.delete_files(&files);
                            }
                            cx.notify();
                        }),
                    )),
            ));
        }
        if let Some(file) = &files.current {
            let download = file.clone();
            let remove = file.clone();
            let info = div()
                .px(px(18.))
                .py(px(12.))
                .child(div().truncate().child(file.name.clone()))
                .child(hint(format!(
                    "{}  ·  {}",
                    source(file),
                    size_label(file.size)
                )));
            let preview = div()
                .id("preview-content")
                .flex_1()
                .min_h_0()
                .overflow_scroll()
                .px(px(12.));
            let preview = match &files.preview {
                None => preview.child(hint("Loading preview…")),
                Some(Preview::Info(t)) => preview.child(hint(t.clone())),
                Some(Preview::Text(t)) => {
                    let content = t.clone();
                    preview.child(
                        div()
                            .font_family(FAMILY)
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .child(content),
                    )
                }
                Some(Preview::Image((bitmap, width, height))) => {
                    let scale =
                        ((f32::from(w.viewport_size().width) - 30.) / width).min(1.) * files.zoom;
                    preview
                        .child(
                            img(bitmap.clone())
                                .w(px(width * scale))
                                .h(px(height * scale)),
                        )
                        .on_pinch(cx.listener(|s, e: &PinchEvent, _, cx| {
                            s.files.zoom = (s.files.zoom * (1. + e.delta)).clamp(1., 6.);
                            cx.notify();
                        }))
                }
            };
            return panel.child(info).child(preview).child(
                group()
                    .m(px(14.))
                    .when(matches!(files.preview, Some(Preview::Text(_))), |d| {
                        d.child(row("copy-file", LucideIcon::Copy, "Copy preview").on_click(
                            cx.listener(|s, _, _, cx| {
                                if let Some(Preview::Text(t)) = &s.files.preview {
                                    cx.write_to_clipboard(ClipboardItem::new_string(t.clone()));
                                }
                            }),
                        ))
                    })
                    .when(picker, |d| {
                        d.child(
                            row("save-file", LucideIcon::Download, "Save to device").on_click(
                                cx.listener(move |s, _, _, cx| {
                                    s.pick(Document::Export, Some(download.clone()), cx)
                                }),
                            ),
                        )
                    })
                    .child(
                        row("remove-file", LucideIcon::Trash, "Remove from session").on_click(
                            cx.listener(move |s, _, _, cx| {
                                s.files.remove = vec![remove.clone()];
                                cx.notify();
                            }),
                        ),
                    ),
            );
        }
        let mut body = div();
        if picker {
            body = body.child(section("Paste into terminal")).child(
                group()
                    .child(
                        row(
                            "upload-file",
                            LucideIcon::Upload,
                            "Upload file and paste path",
                        )
                        .on_click(cx.listener(|s, _, _, cx| s.pick(Document::Import, None, cx))),
                    )
                    .child(
                        row(
                            "paste-image",
                            LucideIcon::ClipboardPaste,
                            "Paste clipboard image",
                        )
                        .on_click(cx.listener(|s, _, _, cx| s.pick(Document::Clipboard, None, cx))),
                    ),
            );
        }
        body = body.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .mt(px(12.))
                .child(section("Shared files"))
                .child(self.button(
                    "refresh-files",
                    LucideIcon::RefreshCw,
                    "Refresh files",
                    |s, _, cx| {
                        s.notice = None;
                        if let Some(live) = &s.live {
                            live.files();
                        }
                        cx.notify()
                    },
                    cx,
                )),
        );
        if let Some(list) = &files.list {
            let mut items = group();
            for (i, file) in list.iter().enumerate() {
                let selected = file.clone();
                let icon = if file.media_type.is_image() {
                    LucideIcon::Image
                } else {
                    LucideIcon::File
                };
                items = items.child(
                    div()
                        .id(("session-file", i))
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .h(px(66.))
                        .px(px(14.))
                        .active(|d| d.bg(rgb(BORDER)))
                        .child(lucide_icon(icon).size(px(21.)).color(rgb(TEXT)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(div().truncate().child(file.name.clone()))
                                .child(
                                    div()
                                        .mt(px(3.))
                                        .text_size(px(13.))
                                        .text_color(rgb(MUTED))
                                        .child(format!(
                                            "{}  ·  {}",
                                            source(file),
                                            size_label(file.size)
                                        )),
                                ),
                        )
                        .child(chevron())
                        .on_click(
                            cx.listener(move |s, _, _, cx| s.view_file(selected.clone(), cx)),
                        ),
                );
            }
            if list.is_empty() {
                body = body.child(hint("No files in this session yet."));
            } else {
                body = body.child(items).child(group().mt(px(16.)).child(
                    row("remove-all", LucideIcon::Trash, "Remove all files").on_click(cx.listener(
                        |s, _, _, cx| {
                            s.files.remove = s.files.list.clone().unwrap_or_default();
                            cx.notify();
                        },
                    )),
                ));
            }
        } else {
            body = body.child(hint("Loading files…"))
        }
        panel.child(scroll("shared-files", body))
    }
}
