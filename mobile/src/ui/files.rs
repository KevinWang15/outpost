//! Session files from the current pane. Visualizations open only on request.
//! Limit text layout independently from the protocol's download limits.
use super::{controls::*, *};
use mobile::{
    MobileAction, action_sheet, grouped_list, grouped_row, selection_mode, selection_row,
    zoomable_view,
};
use outpost_protocol::files::{
    PreviewKind, SessionFile, SessionFileSource, VISUALIZATION_SUFFIX, preview_kind, preview_limit,
    sandboxed_html,
};
use serde_json::Value;
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct Browser {
    pub(super) changed: bool,
    pub(super) generation: u64,
    pub(super) list: Option<Vec<SessionFile>>,
    current: Option<SessionFile>,
    preview: Option<Preview>,
    remove: Vec<SessionFile>,
    selected: HashSet<String>,
    pub(super) task: Option<Task<()>>,
    pub(super) progress: Option<String>,
    pub(super) cancellable: bool,
}
enum Preview {
    Image(Bitmap),
    Visualization(String),
    Text(String),
    Info(String),
}

impl Browser {
    pub fn transferring(&self) -> bool {
        self.task.is_some()
    }
    pub(super) fn has_preview(&self) -> bool {
        self.current.is_some()
    }

    pub(super) fn can_swipe_back(&self) -> bool {
        !self.transferring()
            && self.remove.is_empty()
            && self.selected.is_empty()
            && !matches!(self.preview, Some(Preview::Image(_)))
    }

    pub fn back(&mut self) -> bool {
        if !self.remove.is_empty() {
            self.remove.clear();
            return true;
        }
        if !self.selected.is_empty() {
            self.selected.clear();
            return true;
        }
        self.preview = None;
        self.current.take().is_some()
    }
    fn update_list(&mut self, items: Vec<SessionFile>) {
        if self.current.as_ref().is_some_and(|f| !items.contains(f)) {
            self.current = None;
            self.preview = None;
        }
        if !self.selected.is_empty() {
            self.selected = items
                .iter()
                .filter(|file| self.selected.contains(&file.id))
                .map(|file| file.id.clone())
                .collect();
        }
        self.list = Some(items);
    }

    fn select_all(&mut self) {
        self.selected = self
            .list
            .iter()
            .flatten()
            .map(|file| file.id.clone())
            .collect();
    }

    fn review_selection(&mut self) {
        self.remove = self
            .list
            .iter()
            .flatten()
            .filter(|f| self.selected.contains(&f.id))
            .cloned()
            .collect();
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
    if file.name.ends_with(VISUALIZATION_SUFFIX) {
        return "Visualization";
    }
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
            Some("filesChanged") if self.page != Page::Files => files.changed = true,
            Some("filesChanged") => {
                if let Some(live) = &self.live {
                    live.files();
                }
            }
            Some("files") if self.page == Page::Files => {
                if let Ok(items) = serde_json::from_value::<Vec<SessionFile>>(v["files"].clone())
                    && items.iter().all(|f| f.validate().is_ok())
                {
                    files.update_list(items);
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
        let chart = self.files.current.as_ref().is_some_and(|file| {
            kind == PreviewKind::Html && file.name.ends_with(VISUALIZATION_SUFFIX)
        }) && self.platform.is_some_and(|p| p.preview_html.is_some());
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
                            Ok(s) if chart && !s.contains('\0') => {
                                Preview::Visualization(sandboxed_html("Visualization", s))
                            }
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

    pub(super) fn file_view(&self, cx: &mut Context<Self>) -> Div {
        // The sheet dismisses before running the action. Capture exactly the
        // files the user reviewed, even if another viewer uploads during it.
        let remove = self.files.remove.clone();
        let what = match remove.as_slice() {
            [] => "files".into(),
            [one] => one.name.clone(),
            many => format!("{} files", many.len()),
        };
        let sheet = action_sheet(
            "remove-files",
            !remove.is_empty(),
            cx.listener(|s, _, _, cx| {
                s.files.remove.clear();
                cx.notify();
            }),
        )
        .title(format!("Remove {what}?"))
        .action(
            MobileAction::new(
                "Remove for all viewers",
                LucideIcon::Trash,
                cx.listener(move |s, _, _, cx| {
                    if let Some(live) = &s.live {
                        live.delete_files(&remove);
                    }
                    s.files.selected.clear();
                    cx.notify();
                }),
            )
            .destructive(),
        );
        div()
            .relative()
            .size_full()
            .child(self.file_content(self.files.current.as_ref(), cx))
            .child(sheet)
    }

    fn file_toolbar(&self, file: &SessionFile, picker: bool, cx: &mut Context<Self>) -> Div {
        let remove = file.clone();
        div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .bg(rgb(PANEL))
            .border_t_1()
            .border_color(rgb(BORDER))
            .pl(px(18.))
            .pr(px(6.))
            .py(px(5.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(14.))
                    .text_color(rgb(MUTED))
                    .child(format!("{}  ·  {}", source(file), size_label(file.size))),
            )
            .when(matches!(self.files.preview, Some(Preview::Text(_))), |d| {
                d.child(self.button(
                    "copy-file",
                    LucideIcon::Copy,
                    "Copy preview",
                    |s, w, cx| {
                        if let Some(Preview::Text(t)) = &s.files.preview {
                            cx.write_to_clipboard(ClipboardItem::new_string(t.clone()));
                            w.haptic_feedback(HapticFeedback::Selection);
                        }
                    },
                    cx,
                ))
            })
            .when(picker, |d| {
                let download = file.clone();
                d.child(self.button(
                    "save-file",
                    LucideIcon::Download,
                    "Save to device",
                    move |s, _, cx| s.pick(Document::Export, Some(download.clone()), cx),
                    cx,
                ))
            })
            .child(self.button(
                "remove-file",
                LucideIcon::Trash,
                "Remove from session",
                move |s, _, cx| {
                    s.files.remove = vec![remove.clone()];
                    cx.notify();
                },
                cx,
            ))
    }

    pub(super) fn file_content(
        &self,
        current: Option<&SessionFile>,
        cx: &mut Context<Self>,
    ) -> Div {
        let files = &self.files;
        let picker = self.platform.is_some_and(|p| p.document.is_some());
        let selecting = !files.selected.is_empty();
        let panel = if selecting {
            div()
                .size_full()
                .flex()
                .flex_col()
                .text_size(px(16.))
                .child(
                    selection_mode(
                        "file-selection",
                        files.selected.len(),
                        cx.listener(|s, _, w, cx| s.close_panel(w, cx)),
                    )
                    .action(MobileAction::new(
                        "Remove selected files",
                        LucideIcon::Trash,
                        cx.listener(|s, _, _, cx| {
                            s.files.review_selection();
                            cx.notify();
                        }),
                    )),
                )
                .when_some(self.notice.clone(), |s, msg| s.child(self.banner(msg, cx)))
        } else {
            let title = current.map_or("Session files", |f| &f.name);
            self.panel(title.to_owned(), cx)
        };
        if let Some(progress) = files.progress.clone() {
            return panel.child(div().px(px(18.)).child(section(progress)).when(
                files.cancellable,
                |d| {
                    d.child(grouped_list().child(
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
        if let Some(file) = current {
            let toolbar = self.file_toolbar(file, picker, cx);
            let preview = div().flex_1().min_h_0().px(px(12.));
            let preview = match &files.preview {
                None => preview.child(hint("Loading preview…")),
                Some(Preview::Info(t)) => preview.child(hint(t.clone())),
                Some(Preview::Visualization(_)) => preview
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(px(18.))
                    .px(px(28.))
                    .child(
                        div().flex().justify_center().child(
                            lucide_icon(LucideIcon::ChartColumn)
                                .size(px(48.))
                                .color(rgb(MUTED)),
                        ),
                    )
                    .child(
                        action("open-visualization", "Open visualization", true).on_click(
                            cx.listener(|s, _, _, cx| {
                                if let Some(Preview::Visualization(html)) = &s.files.preview
                                    && let Some(open) = s.platform.and_then(|p| p.preview_html)
                                    && !open(html)
                                {
                                    s.notice = Some("Couldn’t open the visualization.".into());
                                    cx.notify();
                                }
                            }),
                        ),
                    ),
                Some(Preview::Text(t))
                    if preview_kind(&file.name, file.media_type) == Some(PreviewKind::Markdown) =>
                {
                    preview.child(
                        div()
                            .id(SharedString::from(format!("document-{}", file.id)))
                            .size_full()
                            .overflow_y_scroll()
                            .child(gpui::components::markdown(
                                SharedString::from(file.id.clone()),
                                SharedString::from(t.clone()),
                            )),
                    )
                }
                Some(Preview::Text(t)) => {
                    let content = t.clone();
                    preview.child(
                        div()
                            .id("preview-content")
                            .size_full()
                            .overflow_scroll()
                            .child(
                                div()
                                    .font_family(FAMILY)
                                    .text_size(px(13.))
                                    .line_height(px(18.))
                                    .child(content),
                            ),
                    )
                }
                Some(Preview::Image((bitmap, _, _))) => preview.child(
                    zoomable_view(file.id.clone())
                        .max_zoom(6.)
                        .controls(true)
                        .child(
                            div().size_full().flex().flex_col().child(
                                img(bitmap.clone())
                                    .flex_1()
                                    .min_h_0()
                                    .w_full()
                                    .object_fit(ObjectFit::Contain),
                            ),
                        ),
                ),
            };
            let list = files.list.as_deref().unwrap_or_default();
            let Some(index) = list
                .iter()
                .position(|f| f.id == file.id)
                .filter(|_| list.len() > 1)
            else {
                return panel.child(preview).child(toolbar);
            };
            // The pager keeps just the active preview decoded. Neighboring slots
            // show names until the drag commits and the server sends that file.
            let mut active = Some(preview);
            let pager = mobile::swipe_pager(
                "session-files",
                index,
                cx.listener(|s, i: &usize, _, cx| {
                    if let Some(next) = s.files.list.as_ref().and_then(|list| list.get(*i)).cloned()
                    {
                        s.view_file(next, cx);
                    }
                }),
            )
            .gestures_enabled(!files.transferring())
            .children(list.iter().enumerate().map(|(i, f)| {
                if i == index {
                    active.take().unwrap().size_full()
                } else {
                    div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(hint(f.name.clone()))
                }
            }));
            return panel
                .child(div().flex_1().min_h_0().child(pager))
                .child(toolbar);
        }
        let mut body = div();
        if picker {
            let uploads = grouped_list()
                .title("Paste into terminal")
                .child(
                    row(
                        "upload-file",
                        LucideIcon::Upload,
                        "Upload file and paste path",
                    )
                    .when(!selecting, |r| {
                        r.on_click(cx.listener(|s, _, _, cx| s.pick(Document::Import, None, cx)))
                    }),
                )
                .child(
                    row(
                        "paste-image",
                        LucideIcon::ClipboardPaste,
                        "Paste clipboard image",
                    )
                    .when(!selecting, |r| {
                        r.on_click(cx.listener(|s, _, _, cx| s.pick(Document::Clipboard, None, cx)))
                    }),
                );
            body = body.child(
                div()
                    .pt(px(14.))
                    .child(uploads)
                    .when(selecting, |d| d.opacity(0.4)),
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
        match &files.list {
            None => body = body.child(hint("Loading files…")),
            Some(list) if list.is_empty() => {
                body = body.child(hint("No files in this session yet."))
            }
            Some(list) => {
                let mut items = grouped_list();
                for file in list {
                    let id = file.id.clone();
                    let open = file.clone();
                    let row = grouped_row(file.name.clone())
                        .icon(if file.media_type.is_image() {
                            LucideIcon::Image
                        } else if file.name.ends_with(VISUALIZATION_SUFFIX) {
                            LucideIcon::ChartColumn
                        } else {
                            LucideIcon::File
                        })
                        .description(format!("{}  ·  {}", source(file), size_label(file.size)))
                        .when(!selecting, |r| r.accessory(chevron()));
                    items = items.child(selection_row(
                        id.clone(),
                        selecting,
                        files.selected.contains(&id),
                        row,
                        cx.listener(move |s, _, _, cx| {
                            if !s.files.selected.remove(&id) {
                                s.files.selected.insert(id.clone());
                            }
                            cx.notify();
                        }),
                        cx.listener(move |s, _, _, cx| s.view_file(open.clone(), cx)),
                    ));
                }
                body =
                    body.child(items)
                        .when(!selecting, |b| {
                            b.child(hint("Touch and hold a file to select it."))
                        })
                        .when(files.selected.len() < list.len(), |b| {
                            b.child(standalone_row(
                                row("select-all", LucideIcon::ListChecks, "Select all files")
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.files.select_all();
                                        cx.notify();
                                    })),
                            ))
                        });
            }
        }
        panel.child(scroll("shared-files", body))
    }
}

#[cfg(all(test, feature = "ui-tests"))]
mod tests {
    use super::{Browser, HashSet, SessionFile, Value};

    #[test]
    fn a_refresh_keeps_selection_by_id_and_never_expands_a_pending_removal() {
        let items: Vec<SessionFile> =
            serde_json::from_value(Value::Array(crate::sample::files())).unwrap();
        let mut files = Browser::default();
        files.update_list(items[..2].to_vec());
        files.select_all();
        files.review_selection();

        // One selected file was removed elsewhere and a new one arrived.
        files.update_list(vec![items[2].clone(), items[1].clone()]);
        assert_eq!(files.selected, HashSet::from([items[1].id.clone()]));
        assert_eq!(files.remove, items[..2]);
        assert!(files.back());
        assert!(files.remove.is_empty());
        assert_eq!(files.selected.len(), 1);
        assert!(files.back());
        assert!(!files.back());
    }
}
