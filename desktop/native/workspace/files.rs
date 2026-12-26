use super::*;
use crate::service::panes::{PreviewKind, preview_kind_of, preview_limit_of};
use bytes::Bytes;
use gpui::components::{Button, SelectableTextState, markdown, selectable_text};
use std::{io::Cursor, path::Path};

#[derive(Default)]
pub(crate) struct FilePreviews {
    entries: HashMap<String, PreviewState>,
    /// The last full image decoded, with its size in pixels.
    most_recent: Option<(String, Arc<Image>, (u32, u32))>,
    /// The last document read, for showing it again without another read.
    most_recent_document: Option<(String, DocumentContent)>,
    pub(crate) badge: SnapshotSource,
}

/// A document a preview read: text to lay out, or a page for the web view.
#[derive(Clone)]
pub(crate) enum DocumentContent {
    Markdown(SharedString),
    Text(SharedString),
    Page(page_view::PageKind, Arc<Vec<u8>>),
    #[cfg(not(web_view))]
    Browser(Arc<tempfile::TempPath>),
}

/// The document the viewer shows.
pub(super) enum Document {
    Markdown(SharedString),
    Text(Entity<SelectableTextState>),
    Page(page_view::PageView),
    #[cfg(not(web_view))]
    Browser(Arc<tempfile::TempPath>),
}
enum PreviewState {
    Loading(u64),
    Ready(Arc<Image>),
    Failed(String),
}
impl FilePreviews {
    pub(super) fn retain(&mut self, files: &[Value]) {
        self.entries
            .retain(|id, _| files.iter().any(|f| f["id"] == *id));
        if self
            .most_recent
            .as_ref()
            .is_some_and(|(id, ..)| !self.entries.contains_key(id))
        {
            self.most_recent = None;
        }
        if self
            .most_recent_document
            .as_ref()
            .is_some_and(|(id, _)| !files.iter().any(|f| f["id"] == *id))
        {
            self.most_recent_document = None;
        }
    }
}
/// How the viewer shows a file (`previewKind`), or None when it has no preview.
fn kind(file: &Value) -> Option<PreviewKind> {
    preview_kind_of(
        file["name"].as_str().unwrap_or(""),
        file["mediaType"].as_str().unwrap_or(""),
    )
}
fn is_image(file: &Value) -> bool {
    kind(file) == Some(PreviewKind::Image)
}
/// Whether the viewer reads the file: it has a preview, and is small enough for it.
fn readable(file: &Value) -> bool {
    kind(file).is_some_and(|kind| {
        file["size"].as_u64().unwrap_or(u64::MAX) <= preview_limit_of(kind)
    })
}
pub(super) fn size_label(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.)
    } else {
        format!("{:.1} MiB", bytes as f64 / 1048576.)
    }
}
fn details(file: &Value) -> String {
    let when = format_time(file["createdAt"].as_str().unwrap_or(""), &chrono::Local);
    format!("{}  ·  {when}", size_label(file["size"].as_u64().unwrap_or(0)))
}

/// A stored time (ISO 8601, usually UTC) in the display timezone, to the minute.
fn format_time<Tz: chrono::TimeZone>(timestamp: &str, timezone: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    match chrono::DateTime::parse_from_rfc3339(timestamp) {
        Ok(at) => at
            .with_timezone(timezone)
            .format("%Y-%m-%d %H:%M")
            .to_string(),
        // Unreadable: show what the server sent rather than nothing.
        Err(_) => timestamp.get(..16).unwrap_or(timestamp).replace('T', " "),
    }
}
fn action(id: &'static str, glyph: LucideIcon, hint: &'static str) -> Button {
    Button::icon(id, glyph)
        .size(ComponentSize::Sm)
        .tooltip_text(hint)
}

impl Workspace {
    pub(super) fn file_saved(&mut self, pane: Option<Id>, path: &Path, cx: &mut Context<Self>) {
        if matches!(self.prefs.notifications, NotificationLevel::Quiet | NotificationLevel::Off)
            || !AlertManager::file_saved(path, cx)
        {
            self.show_toast(pane, format!("Saved {}", path.display()), false, cx);
        }
    }

    pub(super) fn open_files(&mut self, id: Id, w: &mut Window, cx: &mut Context<Self>) {
        self.select(id, w, cx);
        self.overlay = Some(OverlayMenu::Files(id));
        self.focus.focus(w, cx);
        self.panes[&id].read(cx).command("files", json!({}));
        cx.notify();
    }
    /// Show an image the terminal shows inline, in the file viewer.
    pub(super) fn view_inline_image(
        &mut self,
        open: &crate::terminal::OpenInlineImage,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlay = None;
        self.files.preview_id = Some(format!("{INLINE_IMAGE}{}", open.id));
        self.set_preview(Some((open.image.clone(), open.size)));
        self.message.clear();
        self.focus.focus(w, cx);
        cx.notify();
    }
    pub(super) fn view_file(&mut self, id: Id, file: &Value, cx: &mut Context<Self>) {
        self.overlay = None;
        self.files.preview_id = Some(strval(file, "id"));
        let previews = &self.panes[&id].read(cx).file_previews;
        let ready = previews
            .most_recent
            .as_ref()
            .filter(|(key, ..)| file["id"] == *key)
            .map(|(_, image, size)| (image.clone(), *size));
        let document = previews
            .most_recent_document
            .as_ref()
            .filter(|(key, _)| file["id"] == *key)
            .map(|(_, content)| content.clone());
        self.set_preview(ready);
        self.message.clear();
        if let Some(content) = document {
            self.show_document(content, cx);
        } else if self.files.preview.is_none() && readable(file) {
            self.request_preview(id, file, cx);
        }
        cx.notify();
    }
    /// Show a document the viewer's file read.
    pub(super) fn show_document(&mut self, content: DocumentContent, cx: &mut Context<Self>) {
        self.files.document = Some(match content {
            #[cfg(not(web_view))]
            DocumentContent::Browser(path) => Document::Browser(path),
            DocumentContent::Markdown(text) => Document::Markdown(text),
            DocumentContent::Text(text) => Document::Text(cx.new(|cx| {
                SelectableTextState::new(cx).default_value(text)
            })),
            DocumentContent::Page(kind, bytes) => {
                // The page's links open in the system browser, one at a time.
                let (open, links) = async_channel::bounded::<String>(4);
                cx.spawn(async move |_, cx| {
                    while let Ok(url) = links.recv().await {
                        cx.update(|cx| cx.open_url(&url));
                    }
                })
                .detach();
                Document::Page(page_view::PageView::new(kind, bytes, open))
            }
        });
    }
    fn request_preview(&self, pane: Id, file: &Value, cx: &mut Context<Self>) {
        let Some(p) = self.panes.get(&pane) else {
            return;
        };
        p.update(cx, |p, _| {
            let id = strval(file, "id");
            if matches!(
                p.file_previews.entries.get(&id),
                Some(PreviewState::Loading(_))
            ) {
                return;
            }
            p.file_previews.entries.insert(id, PreviewState::Loading(0));
            p.command("preview", json!({"file":file}));
        });
    }
    pub(super) fn preview_bytes_event(
        &mut self,
        remote: u64,
        file: String,
        kind: PreviewKind,
        mime: String,
        data: Bytes,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self
            .remote
            .get(&remote)
            .and_then(|id| self.panes.get(id))
            .cloned()
        else {
            return;
        };
        if !items(&pane.read(cx).files).iter().any(|f| f["id"] == file) {
            return;
        }
        if kind != PreviewKind::Image {
            let work = cx.background_spawn(async move {
                let bytes = data.to_vec();
                let text = || SharedString::from(String::from_utf8_lossy(&bytes).into_owned());
                Ok::<_, anyhow::Error>(match kind {
                    PreviewKind::Markdown => DocumentContent::Markdown(text()),
                    PreviewKind::Text => DocumentContent::Text(text()),
                    PreviewKind::Pdf => DocumentContent::Page(page_view::PageKind::Pdf, Arc::new(bytes)),
                    #[cfg(web_view)]
                    PreviewKind::Html => DocumentContent::Page(page_view::PageKind::Html, Arc::new(bytes)),
                    #[cfg(not(web_view))]
                    PreviewKind::Html => {
                        use std::io::Write;
                        // Keep the sandboxed copy private and remove it with the cached preview.
                        let mut page = tempfile::Builder::new().suffix(".html").tempfile()?;
                        let html = outpost_protocol::files::sandboxed_html("Outpost preview", &String::from_utf8_lossy(&bytes));
                        page.write_all(html.as_bytes())?;
                        DocumentContent::Browser(Arc::new(page.into_temp_path()))
                    }
                    PreviewKind::Image => unreachable!(),
                })
            });
            let pane = pane.downgrade();
            cx.spawn(async move |_, cx| {
                let result = work.await;
                let _ = pane.update(cx, |p, cx| {
                    if !p.file_previews.entries.contains_key(&file) {
                        return;
                    }
                    match result {
                        Ok(content) => {
                            p.file_previews.entries.remove(&file);
                            p.file_previews.most_recent_document =
                                Some((file.clone(), content.clone()));
                            cx.emit(DocumentReady { file, content });
                        }
                        Err(error) => {
                            p.file_previews
                                .entries
                                .insert(file, PreviewState::Failed(error.to_string()));
                        }
                    }
                    cx.emit(PaneChanged);
                });
            })
            .detach();
            return;
        }
        // Decode off the UI thread. Only a small thumbnail is retained for
        // each file row; the window holds the full image while viewing it.
        let work = cx.background_spawn(async move {
            let bytes = data.to_vec();
            let format = ImageFormat::from_mime_type(&mime)
                .ok_or_else(|| anyhow::anyhow!("Unsupported image type."))?;
            let reader = || image::ImageReader::new(Cursor::new(&bytes)).with_guessed_format();
            let (w, h) = reader()?.into_dimensions()?;
            anyhow::ensure!(
                u64::from(w) * u64::from(h) <= 64 * 1024 * 1024,
                "Image is too large to preview."
            );
            let thumbnail = reader()?.decode()?.thumbnail(88, 88);
            let mut png = Cursor::new(Vec::new());
            thumbnail.write_to(&mut png, image::ImageFormat::Png)?;
            Ok::<_, anyhow::Error>((
                Arc::new(Image::from_bytes(format, bytes)),
                Arc::new(Image::from_bytes(ImageFormat::Png, png.into_inner())),
                (w, h),
            ))
        });
        let pane = pane.downgrade();
        cx.spawn(async move |_, cx| {
            let result = work.await;
            let _ = pane.update(cx, |p, cx| {
                if !p.file_previews.entries.contains_key(&file) {
                    return;
                }
                match result {
                    Ok((original, thumb, size)) => {
                        p.file_previews
                            .entries
                            .insert(file.clone(), PreviewState::Ready(thumb));
                        p.file_previews.most_recent =
                            Some((file.clone(), original.clone(), size));
                        cx.emit(PreviewReady {
                            file,
                            image: original,
                            size,
                        });
                    }
                    Err(error) => {
                        p.file_previews
                            .entries
                            .insert(file, PreviewState::Failed(error.to_string()));
                    }
                }
                cx.emit(PaneChanged);
            });
        })
        .detach();
    }

    pub(super) fn file_event(&mut self, remote: u64, e: Value, cx: &mut Context<Self>) {
        let Some(pane) = self
            .remote
            .get(&remote)
            .and_then(|id| self.panes.get(id))
            .cloned()
        else {
            return;
        };
        let file = strval(&e, "id");
        if !items(&pane.read(cx).files).iter().any(|f| f["id"] == file) {
            return;
        }
        match e["event"].as_str() {
            Some("fileProgress") => {
                pane.update(cx, |p, _| {
                    if let Some(PreviewState::Loading(n)) = p.file_previews.entries.get_mut(&file) {
                        *n = e["received"].as_u64().unwrap_or(0);
                    }
                });
            }
            Some("previewFailed") => {
                pane.update(cx, |p, _| {
                    p.file_previews
                        .entries
                        .insert(file, PreviewState::Failed(strval(&e, "message")));
                });
            }
            _ => {}
        }
    }
    pub(super) fn close_viewer(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let was_inline = self
            .files
            .preview_id
            .as_deref()
            .is_some_and(is_inline_image);
        self.files.preview_id = None;
        self.set_preview(None);
        self.overlay = if was_inline {
            None
        } else {
            self.tabs
                .get(self.current)
                .map(|tab| OverlayMenu::Files(tab.active))
        };
        self.restore_focus(w, cx);
        cx.notify();
    }

    fn active_viewer_file(&self, cx: &Context<Self>) -> Option<(Id, Value, usize)> {
        let key = self.files.preview_id.as_deref()?;
        if is_inline_image(key) {
            return None;
        }
        let id = self.tabs.get(self.current)?.active;
        let pane = self.panes.get(&id)?.read(cx);
        let files = items(&pane.files);
        let file = files.iter().find(|f| f["id"] == key)?.clone();
        Some((id, file, files.len()))
    }

    pub(super) fn copy_viewer_image(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(image) = self.files.preview.clone() else {
            return false;
        };
        cx.write_to_clipboard(ClipboardItem::new_image(image.as_ref()));
        self.show_toast(None, "Copied image to clipboard".into(), false, cx);
        true
    }

    pub(super) fn copy_viewer_text(&mut self, cx: &mut Context<Self>) -> bool {
        let text = match &self.files.document {
            Some(Document::Markdown(text)) => text.to_string(),
            Some(Document::Text(state)) => state.read(cx).text().to_string(),
            _ => return false,
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.show_toast(None, "Copied text to clipboard".into(), false, cx);
        true
    }

    pub(super) fn copy_viewer_content(&mut self, cx: &mut Context<Self>) -> bool {
        if self.files.preview.is_some() {
            return self.copy_viewer_image(cx);
        }
        if let Some(Document::Text(state)) = &self.files.document {
            let state = state.clone();
            if state.update(cx, |s, cx| s.copy_selection(cx)) {
                self.show_toast(None, "Copied to clipboard".into(), false, cx);
                return true;
            }
            return self.copy_viewer_text(cx);
        }
        self.copy_viewer_text(cx)
    }

    pub(super) fn select_all_viewer(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(Document::Text(state)) = &self.files.document {
            state.clone().update(cx, |s, cx| {
                s.focus_handle(cx).focus(w, cx);
                s.select_all(cx);
            });
        }
    }

    pub(super) fn save_viewer_file(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self
            .files
            .preview_id
            .as_deref()
            .is_some_and(is_inline_image)
        {
            let Some(image) = self.files.preview.clone() else {
                return;
            };
            let name = format!("terminal-image.{}", image.format().extension());
            let pick = cx.prompt_for_new_path(&home_dir(), Some(&name));
            cx.spawn_in(w, async move |s, cx| {
                if let Ok(Ok(Some(path))) = pick.await {
                    let write_path = path.clone();
                    let saved = cx
                        .background_spawn(async move { std::fs::write(&write_path, image.bytes()) })
                        .await;
                    let _ = s.update_in(cx, |s, w, cx| match saved {
                        Ok(()) => s.file_saved(None, &path, cx),
                        Err(error) => s.show_error(
                            "Could not save the image",
                            error.to_string(),
                            w,
                            cx,
                        ),
                    });
                }
            })
            .detach();
            return;
        }
        let Some((pane, file, _)) = self.active_viewer_file(cx) else {
            return;
        };
        let Some(p) = self.panes.get(&pane).cloned() else {
            return;
        };
        let pick = cx.prompt_for_new_path(&home_dir(), file["name"].as_str());
        cx.spawn(async move |_, cx| {
            if let Ok(Ok(Some(path))) = pick.await {
                p.update(cx, |p, _| {
                    p.command("saveFile", json!({"file": file, "path": path}))
                });
            }
        })
        .detach();
    }

    fn remove_viewer_file(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some((pane, file, _)) = self.active_viewer_file(cx) else {
            return;
        };
        let Some(p) = self.panes.get(&pane).cloned() else {
            return;
        };
        confirm(
            "Remove session file?",
            &strval(&file, "name"),
            ["Cancel", "Remove"],
            w,
            cx,
            move |_, _, cx| {
                p.read(cx).command("deleteFile", json!({"file": file}));
            },
        );
    }

    pub(super) fn open_file_context_menu(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if self.files.preview.is_none() || self.files.view.is_none() {
            return;
        }
        self.overlay = Some(OverlayMenu::FileContext(position));
        cx.notify();
    }

    fn browse_file(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(p) = self.active() else { return };
        let files = items(&p.read(cx).files);
        if let Some(index) = files
            .iter()
            .position(|f| f["id"].as_str() == self.files.preview_id.as_deref())
            && files.len() > 1
        {
            let next = (index as isize + delta).rem_euclid(files.len() as isize) as usize;
            let file = files[next].clone();
            self.view_file(self.tabs[self.current].active, &file, cx);
        }
    }

    pub(super) fn file_key(
        &mut self,
        e: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mac = cfg!(target_os = "macos");
        let m = e.keystroke.modifiers;
        let key = e.keystroke.key.as_str();
        let no_mod = !m.control && !m.alt && !m.platform && !m.shift;
        let shift_only = m.shift && !m.control && !m.alt && !m.platform;
        let accel = if mac {
            m.platform && !m.control && !m.alt && !m.shift
        } else {
            m.control && !m.platform && !m.alt && !m.shift
        };
        let accel_any_shift = if mac {
            m.platform && !m.control && !m.alt
        } else {
            m.control && !m.platform && !m.alt
        };

        if self.files.preview_id.is_some() {
            let center = point(0., 0.);
            let has_image = self.files.preview.is_some();
            let handled = if accel && key == "c" && has_image {
                self.copy_viewer_image(cx)
            } else if accel
                && key == "a"
                && matches!(self.files.document, Some(Document::Text(_)))
            {
                self.select_all_viewer(w, cx);
                true
            } else if accel && key == "s" {
                self.save_viewer_file(w, cx);
                true
            } else if no_mod && key == "left" {
                self.browse_file(-1, cx);
                true
            } else if no_mod && key == "right" {
                self.browse_file(1, cx);
                true
            } else if has_image && (no_mod || shift_only || accel_any_shift) && matches!(key, "=" | "+") {
                self.zoom_image(|v, s| v.zoom(image_view::STEP, center, s), w, cx);
                true
            } else if has_image && (no_mod || accel) && key == "-" {
                self.zoom_image(|v, s| v.zoom(1. / image_view::STEP, center, s), w, cx);
                true
            } else if has_image && (no_mod || accel) && key == "0" {
                self.zoom_image(|v, s| v.zoom_to(None, center, s), w, cx);
                true
            } else if has_image && (no_mod || accel) && key == "1" {
                self.zoom_image(|v, s| v.zoom_to(Some(1.), center, s), w, cx);
                true
            } else if has_image
                && ((shift_only && key == "f10") || (no_mod && key == "contextmenu"))
            {
                if let Some(bounds) = self.files.stage {
                    self.open_file_context_menu(bounds.center(), cx);
                }
                true
            } else {
                false
            };
            if handled {
                w.prevent_default();
                cx.stop_propagation();
            }
            // Return true so hidden terminal shortcuts behind the viewer never fire,
            // while unhandled keys (e.g. Escape, text Cmd+C/Cmd+A, Quit) still reach
            // document widgets, popup menus, bubble handlers, and OS keybindings.
            return true;
        }
        if matches!(self.overlay, Some(OverlayMenu::Files(_))) && no_mod && key == "escape" {
            self.show(Page::Terminal, w, cx);
            w.prevent_default();
            cx.stop_propagation();
            return true;
        }
        false
    }

    pub(super) fn file_key_bubble(
        &mut self,
        e: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let m = e.keystroke.modifiers;
        if self.files.preview_id.is_none()
            || e.keystroke.key != "escape"
            || m.control
            || m.alt
            || m.platform
            || m.shift
        {
            return;
        }
        if matches!(self.overlay, Some(OverlayMenu::FileContext(..))) {
            self.overlay = None;
            w.prevent_default();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        // Clear any lingering text selection on the first Escape even if the
        // text widget did not hold focus (e.g. after Edit -> Select all).
        if let Some(Document::Text(st)) = &self.files.document {
            let st = st.clone();
            if st.read(cx).has_selection() {
                st.update(cx, |s, cx| s.clear_selection(cx));
                w.prevent_default();
                cx.stop_propagation();
                return;
            }
        }
        self.close_viewer(w, cx);
        w.prevent_default();
        cx.stop_propagation();
    }
    fn file_actions(&self, pane: Id, file: &Value, cx: &Context<Self>) -> Div {
        let save = file.clone();
        let remove = file.clone();
        row()
            .gap(px(2.))
            .child(
                action("save-file", LucideIcon::Download, "Save as…").on_click(cx.listener(
                    move |s, _, _, cx| {
                        let p = s.panes[&pane].clone();
                        let pick = cx.prompt_for_new_path(&home_dir(), save["name"].as_str());
                        let file = save.clone();
                        cx.spawn(async move |_, cx| {
                            if let Ok(Ok(Some(path))) = pick.await {
                                p.update(cx, |p, _| {
                                    p.command("saveFile", json!({"file":file,"path":path}))
                                });
                            }
                        })
                        .detach();
                    },
                )),
            )
            .child(
                action("remove-file", LucideIcon::Trash, "Remove from session").on_click(
                    cx.listener(move |s, _, w, cx| {
                        let p = s.panes[&pane].clone();
                        let file = remove.clone();
                        confirm(
                            "Remove session file?",
                            &strval(&file, "name"),
                            ["Cancel", "Remove"],
                            w,
                            cx,
                            move |_, _, cx| {
                                p.read(cx).command("deleteFile", json!({"file":file}));
                            },
                        );
                    }),
                ),
            )
    }
    /// Remove every file the panel lists from the session, once confirmed.
    pub(super) fn remove_all_files(&mut self, id: Id, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.panes.get(&id).cloned() else {
            return;
        };
        let all: Vec<Value> = items(&p.read(cx).files).to_vec();
        if all.is_empty() {
            return;
        }
        let title = if all.len() == 1 {
            "Remove the session file?".to_owned()
        } else {
            format!("Remove all {} session files?", all.len())
        };
        confirm(
            &title,
            "They are deleted from the session's machine. Copies you saved elsewhere stay.",
            ["Cancel", "Remove all"],
            w,
            cx,
            move |_, _, cx| p.read(cx).command("deleteFiles", json!({ "files": all })),
        );
    }

    pub(super) fn prefetch_thumbnail(&self, cx: &mut Context<Self>) {
        let Some(OverlayMenu::Files(id)) = self.overlay else {
            return;
        };
        let Some(pane) = self.panes.get(&id) else {
            return;
        };
        let pane = pane.read(cx);
        if pane
            .file_previews
            .entries
            .values()
            .any(|s| matches!(s, PreviewState::Loading(_)))
        {
            return;
        }
        // Warm the visible dropdown rows one at a time. Opening a different file
        // can queue behind at most one speculative read.
        if let Some(file) = items(&pane.files)
            .iter()
            .take(6)
            .find(|f| {
                is_image(f)
                    && !pane
                        .file_previews
                        .entries
                        .contains_key(f["id"].as_str().unwrap_or(""))
            })
            .cloned()
        {
            self.request_preview(id, &file, cx);
        }
    }
    pub(super) fn files_dropdown(
        &self,
        id: Id,
        pane: &Pane,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let open = self.overlay == Some(OverlayMenu::Files(id));
        let files = items(&pane.files);
        let trigger = Button::new(("files-trigger", id))
            .outline()
            .size(ComponentSize::Sm)
            .leading_icon(LucideIcon::Files)
            .label(files.len().to_string())
            .tooltip_text("Session files · drag to move")
            .bg(rgb(0x191919))
            .on_click(cx.listener(move |s, e: &ClickEvent, w, cx| {
                // A press that dragged the button moved it; it does not open the files.
                if matches!(e, ClickEvent::Mouse(_)) && std::mem::take(&mut s.files_dragged) {
                    return;
                }
                if s.overlay == Some(OverlayMenu::Files(id)) {
                    s.show(Page::Terminal, w, cx);
                } else {
                    s.open_files(id, w, cx);
                }
            }));
        let badge = pane.file_previews.badge.clone();
        let pop = popover(("files-popover", id), open)
            .anchor(Anchor::TopRight)
            .trigger(
                div()
                    .w_0()
                    .flex()
                    .justify_end()
                    // The button floats over the terminal: it takes its own clicks,
                    // and the program in the terminal must not receive them too.
                    .child(snapshot_source(
                        &badge,
                        div()
                            .id(("files-trigger-area", id))
                            .occlude()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |s, e: &MouseDownEvent, _, cx| {
                                    s.start_files_drag(id, e.position, cx)
                                }),
                            )
                            .child(trigger.flex_none())
                            .child(files_drag_tracker(cx)),
                    )),
            )
            .w(px(365.))
            .p(px(8.))
            .bg(rgb(0x191919))
            .on_close(cx.listener(move |s, _, w, cx| {
                if s.overlay == Some(OverlayMenu::Files(id))
                    && !badge
                        .bounds()
                        .is_some_and(|b| b.contains(&w.mouse_position()))
                {
                    s.show(Page::Terminal, w, cx);
                }
            }));
        if !open {
            return pop;
        }
        let header = row()
            .px(px(6.))
            .child(text("Session files", 14., TEXT).font_weight(FontWeight::SEMIBOLD))
            .child(text(files.len().to_string(), 12., MUTED))
            .child(div().flex_1())
            .when(!files.is_empty(), |header| {
                header.child(
                    action("remove-all-files", LucideIcon::Trash, "Remove all session files")
                        .on_click(cx.listener(move |s, _, w, cx| s.remove_all_files(id, w, cx))),
                )
            })
            .child(
                action("refresh-files", LucideIcon::RefreshCw, "Refresh files").on_click(
                    cx.listener(move |s, _, _, cx| {
                        s.panes[&id].read(cx).command("files", json!({}))
                    }),
                ),
            )
            .child(
                action("close-files", LucideIcon::X, "Close files")
                    .on_click(cx.listener(|s, _, w, cx| s.show(Page::Terminal, w, cx))),
            );
        let mut rows = col().id("file-rows").max_h(px(300.)).overflow_y_scroll();
        for file in files {
            let key = strval(file, "id");
            let thumb = match pane.file_previews.entries.get(&key) {
                Some(PreviewState::Ready(thumb)) => img(thumb.clone())
                    .size(px(38.))
                    .object_fit(ObjectFit::Cover)
                    .into_any_element(),
                _ => lucide_icon(match kind(file) {
                    Some(PreviewKind::Image) => LucideIcon::Image,
                    Some(PreviewKind::Html) if strval(file, "name").ends_with(outpost_protocol::files::VISUALIZATION_SUFFIX) => LucideIcon::ChartColumn,
                    Some(_) => LucideIcon::FileText,
                    None => LucideIcon::File,
                })
                .size(px(19.))
                .into_any_element(),
            };
            let value = file.clone();
            rows = rows.child(
                row()
                    .id(SharedString::from(key))
                    .gap(px(4.))
                    .rounded(px(6.))
                    .px(px(4.))
                    .py(px(3.))
                    .hover(|d| d.bg(rgb(0x252525)))
                    .child(
                        row()
                            .id("open-file")
                            .flex_1()
                            .cursor_pointer()
                            .on_click(cx.listener(move |s, _, _, cx| s.view_file(id, &value, cx)))
                            .child(
                                div()
                                    .size(px(38.))
                                    .flex_none()
                                    .rounded(px(5.))
                                    .overflow_hidden()
                                    .flex()
                                    .justify_center()
                                    .items_center()
                                    .bg(rgb(0x252525))
                                    .child(thumb),
                            )
                            .child(
                                col()
                                    .flex_1()
                                    .child(text(strval(file, "name"), 13., TEXT).truncate())
                                    .child(text(details(file), 11., MUTED).truncate()),
                            ),
                    )
                    .child(self.file_actions(id, file, cx)),
            );
        }
        pop.child(header).child(rows).when(files.is_empty(), |p| {
            p.child(text("No session files.", 13., MUTED).p(px(12.)))
        })
    }
    pub(super) fn file_context_menu_overlay(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let position = match self.overlay {
            Some(OverlayMenu::FileContext(pos))
                if self.files.preview.is_some() && self.files.view.is_some() =>
            {
                Some(pos)
            }
            _ => None,
        };
        let mut menu = popup_menu("file-viewer-context-menu", position)
            .min_width(px(212.))
            .on_close(cx.listener(|s, _, _, cx| {
                if matches!(s.overlay, Some(OverlayMenu::FileContext(..))) {
                    s.overlay = None;
                    cx.notify();
                }
            }));

        if let (Some(pos), Some(view)) = (position, self.files.view) {
            let mac = cfg!(target_os = "macos");
            let stage = self.files.stage.map(stage_size);
            let shown = self.files.zooming.map_or(view, |(_, _, to)| to);
            let fitted = shown.fitted();
            let at_actual_size = stage.is_some_and(|s| (shown.scale(s) - 1.).abs() < 1e-3);
            let can_zoom_in = stage.is_some_and(|s| {
                shown.scale(s) < image_view::MAX_SCALE.max(shown.fit(s)) * 0.9999
            });
            let can_zoom_out =
                stage.is_some_and(|s| shown.scale(s) > shown.fit(s) * 1.0001);
            let anchor = self.stage_point(pos).map_or(point(0., 0.), |(_, a)| a);
            let session_file = self.active_viewer_file(cx);

            menu = menu
                .entry(
                    MenuEntry::item_with_icon(
                        "Copy image",
                        LucideIcon::Copy,
                        cx.listener(|s, _, _, cx| {
                            s.copy_viewer_image(cx);
                        }),
                    )
                    .with_shortcut(if mac { "⌘C" } else { "Ctrl+C" }),
                )
                .entry(
                    MenuEntry::item_with_icon(
                        "Save as…",
                        LucideIcon::Download,
                        cx.listener(|s, _, w, cx| {
                            s.save_viewer_file(w, cx);
                        }),
                    )
                    .with_shortcut(if mac { "⌘S" } else { "Ctrl+S" }),
                )
                .entry(MenuEntry::Separator)
                .entry(
                    MenuEntry::item_with_icon(
                        "Zoom in",
                        LucideIcon::ZoomIn,
                        cx.listener(move |s, _, w, cx| {
                            s.zoom_image(|v, st| v.zoom(image_view::STEP, anchor, st), w, cx);
                        }),
                    )
                    .with_shortcut("+")
                    .with_disabled(!can_zoom_in),
                )
                .entry(
                    MenuEntry::item_with_icon(
                        "Zoom out",
                        LucideIcon::ZoomOut,
                        cx.listener(move |s, _, w, cx| {
                            s.zoom_image(|v, st| v.zoom(1. / image_view::STEP, anchor, st), w, cx);
                        }),
                    )
                    .with_shortcut("−")
                    .with_disabled(!can_zoom_out),
                )
                .entry(
                    MenuEntry::item_with_icon(
                        "Actual size",
                        LucideIcon::Maximize2,
                        cx.listener(move |s, _, w, cx| {
                            s.zoom_image(|v, st| v.zoom_to(Some(1.), anchor, st), w, cx);
                        }),
                    )
                    .with_shortcut("1")
                    .with_disabled(at_actual_size),
                )
                .entry(
                    MenuEntry::item_with_icon(
                        "Fit to window",
                        LucideIcon::Minimize2,
                        cx.listener(|s, _, w, cx| {
                            s.zoom_image(|v, st| v.zoom_to(None, point(0., 0.), st), w, cx);
                        }),
                    )
                    .with_shortcut("0")
                    .with_disabled(fitted),
                );

            if let Some((_, _, total)) = session_file {
                menu = menu.entry(MenuEntry::Separator);
                if total > 1 {
                    menu = menu
                        .entry(
                            MenuEntry::item_with_icon(
                                "Previous file",
                                LucideIcon::ChevronLeft,
                                cx.listener(|s, _, _, cx| s.browse_file(-1, cx)),
                            )
                            .with_shortcut("←"),
                        )
                        .entry(
                            MenuEntry::item_with_icon(
                                "Next file",
                                LucideIcon::ChevronRight,
                                cx.listener(|s, _, _, cx| s.browse_file(1, cx)),
                            )
                            .with_shortcut("→"),
                        )
                        .entry(MenuEntry::Separator);
                }
                menu = menu.entry(MenuEntry::destructive_item(
                    "Remove from session",
                    Some(LucideIcon::Trash),
                    cx.listener(|s, _, w, cx| s.remove_viewer_file(w, cx)),
                ));
            }
        }

        menu
    }

    pub(super) fn file_viewer(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let key = self.files.preview_id.as_deref()?;
        if is_inline_image(key) {
            return self.inline_image_viewer(cx);
        }
        let id = self.tabs.get(self.current)?.active;
        let pane = self.panes.get(&id)?.read(cx);
        let files = items(&pane.files);
        let idx = files.iter().position(|f| f["id"] == key)?;
        let file = &files[idx];
        let stage = if let (Some(image), Some(view)) = (&self.files.preview, self.files.view) {
            self.image_stage(image.clone(), view, cx)
        } else if let Some(document) = &self.files.document {
            document_stage(key, document)
        } else if kind(file).is_none() {
            empty_state(LucideIcon::File, "Preview not supported")
                .description("Save this file to open it locally.")
                .into_any_element()
        } else if !readable(file) {
            empty_state(LucideIcon::File, "Too large to preview")
                .description("Save this file to open it locally.")
                .into_any_element()
        } else if let Some(PreviewState::Failed(reason)) = pane.file_previews.entries.get(key) {
            let file = file.clone();
            empty_state(LucideIcon::ImageOff, "Could not load preview")
                .description(reason.clone())
                .action(
                    Button::new("retry-preview")
                        .secondary()
                        .label("Retry preview")
                        .on_click(cx.listener(move |s, _, _, cx| s.view_file(id, &file, cx))),
                )
                .into_any_element()
        } else {
            let n = match pane.file_previews.entries.get(key) {
                Some(PreviewState::Loading(n)) => *n,
                _ => 0,
            };
            let size = file["size"].as_u64().unwrap_or(0);
            col()
                .w(px(220.))
                .gap(px(10.))
                .child(text(
                    if n < size {
                        "Loading preview…"
                    } else if is_image(file) {
                        "Preparing image…"
                    } else {
                        "Preparing preview…"
                    },
                    14.,
                    TEXT,
                ))
                .child(progress_bar(n as f32).max(size.max(1) as f32))
                .child(text(
                    format!("{} of {}", size_label(n), size_label(size)),
                    12.,
                    MUTED,
                ))
                .into_any_element()
        };
        let mac = cfg!(target_os = "macos");
        let subtitle = if let Some(view) = self.files.view.filter(|_| self.files.preview.is_some()) {
            let (w, h) = (view.natural.width as u32, view.natural.height as u32);
            format!("{w} × {h}  ·  {}", details(file))
        } else {
            details(file)
        };
        let copy_btn = if self.files.preview.is_some() {
            Some(
                action(
                    "copy-file-image",
                    LucideIcon::Copy,
                    if mac {
                        "Copy image (⌘C)"
                    } else {
                        "Copy image (Ctrl+C)"
                    },
                )
                .on_click(cx.listener(|s, _, _, cx| {
                    s.copy_viewer_image(cx);
                })),
            )
        } else if matches!(
            self.files.document,
            Some(Document::Markdown(_) | Document::Text(_))
        ) {
            Some(
                action("copy-file-text", LucideIcon::Copy, "Copy all text").on_click(cx.listener(
                    |s, _, _, cx| {
                        s.copy_viewer_text(cx);
                    },
                )),
            )
        } else {
            None
        };
        Some(
            col()
                .absolute()
                .inset_0()
                .id("file-viewer")
                .occlude()
                .bg(rgb(0x101010))
                .child(
                    row()
                        .px(px(14.))
                        .when(self.traffic_lights, |r| r.pl(px(82.)))
                        .py(px(8.))
                        .bg(rgb(0x191919))
                        .child(
                            col()
                                .flex_1()
                                .child(
                                    text(strval(file, "name"), 15., TEXT)
                                        .truncate()
                                        .font_weight(FontWeight::SEMIBOLD),
                                )
                                .child(text(subtitle, 12., MUTED)),
                        )
                        .children(copy_btn)
                        .child(self.file_actions(id, file, cx))
                        .child(
                            action("close-viewer", LucideIcon::X, "Close preview (Esc)")
                                .on_click(cx.listener(|s, _, w, cx| s.close_viewer(w, cx))),
                        ),
                )
                .child(
                    row()
                        .flex_1()
                        .min_h_0()
                        .p(px(8.))
                        .child(
                            action("prev-file", LucideIcon::ChevronLeft, "Previous file (←)")
                                .disabled(files.len() < 2)
                                .on_click(cx.listener(|s, _, _, cx| s.browse_file(-1, cx))),
                        )
                        .child(
                            col()
                                .flex_1()
                                .h_full()
                                .items_center()
                                .justify_center()
                                .child(stage),
                        )
                        .child(
                            action("next-file", LucideIcon::ChevronRight, "Next file (→)")
                                .disabled(files.len() < 2)
                                .on_click(cx.listener(|s, _, _, cx| s.browse_file(1, cx))),
                        ),
                )
                .child(
                    row()
                        .justify_center()
                        .gap(px(4.))
                        .py(px(6.))
                        .children(self.zoom_controls(cx))
                        .child(text(format!("{} / {}", idx + 1, files.len()), 12., MUTED)),
                )
                .into_any_element(),
        )
    }
}
/// A mouse wheel's zoom per line it scrolls: three lines, one notch, is a fifth.
const WHEEL_ZOOM: f32 = 1.0627;
const ZOOM_SECS: f32 = 0.16;

fn stage_size(bounds: Bounds<Pixels>) -> Size<f32> {
    size(f32::from(bounds.size.width), f32::from(bounds.size.height))
}

impl Workspace {
    /// Show `ready` (an image and its size in pixels), at its fit, or nothing.
    pub(super) fn set_preview(&mut self, ready: Option<(Arc<Image>, (u32, u32))>) {
        // A page's web view leaves the window with it.
        self.files.document = None;
        // The window may have resized since the viewer last measured its stage.
        self.files.stage = None;
        self.files.view = ready
            .as_ref()
            .map(|(_, (w, h))| image_view::ImageView::new(*w, *h));
        self.files.preview = ready.map(|(image, _)| image);
        self.files.panning = None;
        self.files.zooming = None;
    }

    /// The stage's size, and `position` relative to its center.
    fn stage_point(&self, position: Point<Pixels>) -> Option<(Size<f32>, Point<f32>)> {
        let bounds = self.files.stage?;
        let center = bounds.center();
        Some((
            stage_size(bounds),
            point(
                f32::from(position.x - center.x),
                f32::from(position.y - center.y),
            ),
        ))
    }

    /// Change the view at once, as wheels, pinches and drags do.
    fn adjust_image(
        &mut self,
        change: impl FnOnce(&mut image_view::ImageView, Size<f32>),
        cx: &mut Context<Self>,
    ) {
        let (Some(bounds), Some(view)) = (self.files.stage, self.files.view.as_mut()) else {
            return;
        };
        self.files.zooming = None;
        change(view, stage_size(bounds));
        cx.notify();
    }

    /// Change the view in a short animation, as buttons, keys and double-clicks do.
    pub(super) fn zoom_image(
        &mut self,
        change: impl FnOnce(&mut image_view::ImageView, Size<f32>),
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(bounds), Some(from)) = (self.files.stage, self.files.view) else {
            return;
        };
        // A zoom in progress continues from where its target is.
        let mut to = self.files.zooming.map_or(from, |(_, _, to)| to);
        change(&mut to, stage_size(bounds));
        self.files.zooming = Some((std::time::Instant::now(), from, to));
        self.step_zoom(w, cx);
    }

    fn step_zoom(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let (Some((start, from, to)), Some(bounds)) = (self.files.zooming, self.files.stage) else {
            return;
        };
        let t = (start.elapsed().as_secs_f32() / ZOOM_SECS).clamp(0., 1.);
        let eased = 1. - (1. - t).powi(3);
        if t >= 1. {
            self.files.view = Some(to);
            self.files.zooming = None;
        } else {
            self.files.view = Some(image_view::ImageView::between(
                &from,
                &to,
                eased,
                stage_size(bounds),
            ));
            let weak = cx.weak_entity();
            w.on_next_frame(move |w, cx| {
                let _ = weak.update(cx, |s, cx| s.step_zoom(w, cx));
            });
        }
        cx.notify();
    }

    fn image_stage(
        &self,
        image: Arc<Image>,
        view: image_view::ImageView,
        cx: &Context<Self>,
    ) -> AnyElement {
        let this = cx.weak_entity();
        let picture = canvas(
            move |bounds, w, cx| {
                // Input and the zoom readout use the last measured bounds. Place
                // the picture using this frame's layout, including on resize.
                let _ = this.update(cx, |s, cx| {
                    if s.files.stage != Some(bounds) {
                        s.files.stage = Some(bounds);
                        cx.notify();
                        w.request_animation_frame();
                    }
                });
                let (origin, shown) = view.frame(stage_size(bounds));
                let image_id = image.id();
                let mut picture = img(image)
                    .id(("viewer-image", image_id))
                    .w(px(shown.width))
                    .h(px(shown.height))
                    .object_fit(ObjectFit::Fill)
                    .with_fallback(|| {
                        text(
                            "Could not display this image. Use Save as… to open it locally.",
                            14.,
                            TEXT,
                        )
                        .into_any_element()
                    })
                    .into_any_element();
                picture.prepaint_as_root(
                    bounds.origin + origin.map(px),
                    shown.map(|length| AvailableSpace::Definite(px(length))),
                    w,
                    cx,
                );
                picture
            },
            |_, mut picture, w, cx| picture.paint(w, cx),
        )
        .absolute()
        .size_full();
        let grabbable = self
            .files
            .stage
            .is_some_and(|bounds| view.can_pan(stage_size(bounds)));
        div()
            .id("image-stage")
            .relative()
            .size_full()
            .overflow_hidden()
            .when(grabbable, |d| {
                d.cursor(if self.files.panning.is_some() {
                    CursorStyle::ClosedHand
                } else {
                    CursorStyle::OpenHand
                })
            })
            .on_scroll(cx.listener(|s, e: &ScrollEvent, _, cx| {
                if matches!(s.overlay, Some(OverlayMenu::FileContext(..))) {
                    s.overlay = None;
                }
                let Some((_, anchor)) = s.stage_point(e.position) else {
                    return;
                };
                let zoom = e.modifiers.control || e.modifiers.platform;
                s.adjust_image(
                    |view, stage| match e.delta {
                        // A mouse wheel zooms where it points.
                        ScrollDelta::Lines(lines) => {
                            view.zoom(WHEEL_ZOOM.powf(lines.y), anchor, stage)
                        }
                        // A touchpad scroll moves the image; with Ctrl (or ⌘) it zooms,
                        // as touchpads that send a pinch as Ctrl+scroll expect.
                        ScrollDelta::Pixels(delta) if zoom => {
                            view.zoom((f32::from(delta.y) / 200.).exp(), anchor, stage)
                        }
                        ScrollDelta::Pixels(delta) => {
                            view.pan(point(f32::from(delta.x), f32::from(delta.y)), stage)
                        }
                    },
                    cx,
                );
                cx.stop_propagation();
            }))
            .on_pinch(cx.listener(|s, e: &PinchEvent, _, cx| {
                if matches!(s.overlay, Some(OverlayMenu::FileContext(..))) {
                    s.overlay = None;
                }
                let Some((_, anchor)) = s.stage_point(e.position) else {
                    return;
                };
                s.adjust_image(
                    |view, stage| view.zoom((1. + e.delta).max(0.05), anchor, stage),
                    cx,
                );
                cx.stop_propagation();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|s, e: &MouseDownEvent, _, cx| {
                    s.files.panning = None;
                    s.open_file_context_menu(e.position, cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, e: &MouseDownEvent, w, cx| {
                    if e.click_count == 2 {
                        if let Some((_, anchor)) = s.stage_point(e.position) {
                            s.zoom_image(|view, stage| view.toggle(anchor, stage), w, cx);
                        }
                        return;
                    }
                    if s.files
                        .stage
                        .is_some_and(|b| s.files.view.is_some_and(|v| v.can_pan(stage_size(b))))
                    {
                        s.files.panning = Some(e.position);
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(cx.listener(|s, e: &MouseMoveEvent, _, cx| {
                let Some(last) = s.files.panning else {
                    return;
                };
                if e.pressed_button != Some(MouseButton::Left) {
                    s.files.panning = None;
                    cx.notify();
                    return;
                }
                s.files.panning = Some(e.position);
                let delta = point(
                    f32::from(e.position.x - last.x),
                    f32::from(e.position.y - last.y),
                );
                s.adjust_image(|view, stage| view.pan(delta, stage), cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|s, _: &MouseUpEvent, _, cx| {
                    s.files.panning = None;
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|s, _: &MouseUpEvent, _, cx| {
                    s.files.panning = None;
                    cx.notify();
                }),
            )
            .child(picture)
            .into_any_element()
    }

    /// The viewer for an image the terminal shows inline: the same stage and zoom
    /// as session files, with Copy image and Save as.
    fn inline_image_viewer(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let (image, view) = (self.files.preview.clone()?, self.files.view?);
        let (width, height) = (view.natural.width as u32, view.natural.height as u32);
        let mac = cfg!(target_os = "macos");
        Some(
            col()
                .absolute()
                .inset_0()
                .id("inline-image-viewer")
                .occlude()
                .bg(rgb(0x101010))
                .child(
                    row()
                        .px(px(14.))
                        .when(self.traffic_lights, |r| r.pl(px(82.)))
                        .py(px(8.))
                        .bg(rgb(0x191919))
                        .child(
                            col()
                                .flex_1()
                                .child(
                                    text("Image from the terminal", 15., TEXT)
                                        .truncate()
                                        .font_weight(FontWeight::SEMIBOLD),
                                )
                                .child(text(
                                    format!(
                                        "{width} × {height} · {}",
                                        size_label(image.bytes().len() as u64)
                                    ),
                                    12.,
                                    MUTED,
                                )),
                        )
                        .child(
                            action(
                                "copy-inline-image",
                                LucideIcon::Copy,
                                if mac {
                                    "Copy image (⌘C)"
                                } else {
                                    "Copy image (Ctrl+C)"
                                },
                            )
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.copy_viewer_image(cx);
                            })),
                        )
                        .child(
                            action(
                                "save-inline-image",
                                LucideIcon::Download,
                                if mac { "Save as… (⌘S)" } else { "Save as… (Ctrl+S)" },
                            )
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.save_viewer_file(w, cx);
                            })),
                        )
                        .child(
                            action("close-viewer", LucideIcon::X, "Close preview (Esc)")
                                .on_click(cx.listener(|s, _, w, cx| s.close_viewer(w, cx))),
                        ),
                )
                .child(
                    col()
                        .flex_1()
                        .min_h_0()
                        .p(px(8.))
                        .items_center()
                        .justify_center()
                        .child(self.image_stage(image, view, cx)),
                )
                .child(
                    row()
                        .justify_center()
                        .gap(px(4.))
                        .py(px(6.))
                        .children(self.zoom_controls(cx))
                        .child(text("Esc to close", 12., MUTED)),
                )
                .into_any_element(),
        )
    }

    /// Zoom out, the zoom level (which toggles fit and actual size) and zoom in.
    fn zoom_controls(&self, cx: &Context<Self>) -> Option<Div> {
        let view = self.files.view?;
        self.files.preview.as_ref()?;
        // Lay out the controls even before the stage is measured so displaying
        // its percentage cannot take height away from the opening image.
        let stage = self.files.stage.map(stage_size);
        let shown = self.files.zooming.map_or(view, |(_, _, to)| to);
        let fitted = shown.fitted();
        let percent = stage.map_or_else(|| "…".into(), |s| format!("{}%", shown.percent(s)));
        let can_zoom_in = stage.is_some_and(|s| {
            shown.scale(s) < image_view::MAX_SCALE.max(shown.fit(s)) * 0.9999
        });
        let center = point(0., 0.);
        Some(
            row()
                .gap(px(2.))
                .mr(px(10.))
                .child(
                    action("zoom-out", LucideIcon::ZoomOut, "Zoom out (−)")
                        .disabled(stage.is_none_or(|s| shown.scale(s) <= shown.fit(s) * 1.0001))
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.zoom_image(|v, st| v.zoom(1. / image_view::STEP, center, st), w, cx)
                        })),
                )
                .child(
                    Button::new("zoom-level")
                        .ghost()
                        .size(ComponentSize::Sm)
                        .min_w(px(56.))
                        .label(percent)
                        .tooltip_text(if fitted {
                            "Actual size (1)"
                        } else {
                            "Fit to window (0)"
                        })
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.zoom_image(|v, st| v.toggle(center, st), w, cx)
                        })),
                )
                .child(
                    action("zoom-in", LucideIcon::ZoomIn, "Zoom in (+)")
                        .disabled(!can_zoom_in)
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.zoom_image(|v, st| v.zoom(image_view::STEP, center, st), w, cx)
                        })),
                ),
        )
    }
}

/// A press on a pane's session files button, which becomes a drag once it moves.
pub(crate) struct FilesDrag {
    pane: Id,
    from: Point<Pixels>,
    offset: Point<Pixels>,
    /// Where the button and the terminal were when the press began.
    button: Bounds<Pixels>,
    area: Bounds<Pixels>,
    moved: bool,
}

/// Movement under this many pixels is still a click.
const DRAG_THRESHOLD: f32 = 4.;

/// Follows the pointer for a drag of a files button, wherever it goes in the window,
/// before the terminal sees the events.
fn files_drag_tracker(cx: &Context<Workspace>) -> impl IntoElement {
    let this = cx.weak_entity();
    canvas(
        |_, _, _| {},
        move |_, (), w, _| {
            let moving = this.clone();
            w.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                let _ = moving.update(cx, |s, cx| {
                    if s.files_drag.is_some() && e.pressed_button == Some(MouseButton::Left) {
                        s.drag_files(e.position, cx);
                        cx.stop_propagation();
                    }
                });
            });
            let releasing = this.clone();
            w.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
                if phase != DispatchPhase::Capture || e.button != MouseButton::Left {
                    return;
                }
                let _ = releasing.update(cx, |s, _| {
                    if let Some(drag) = s.files_drag.take() {
                        s.files_dragged = drag.moved;
                    }
                });
            });
        },
    )
    .absolute()
    .size_full()
}

impl Workspace {
    fn start_files_drag(&mut self, id: Id, from: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(pane) = self.panes.get(&id) else { return };
        let pane = pane.read(cx);
        let Some(button) = pane.file_previews.badge.bounds() else { return };
        self.files_dragged = false;
        self.files_drag = Some(FilesDrag {
            pane: id,
            from,
            offset: self.files_offsets.get(&id).copied().unwrap_or_default(),
            button,
            area: pane.grid_bounds(),
            moved: false,
        });
    }

    /// Move the button with the pointer, keeping it inside its terminal.
    fn drag_files(&mut self, to: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(drag) = self.files_drag.as_mut() else { return };
        let delta = to - drag.from;
        if !drag.moved && f32::from(delta.x).hypot(f32::from(delta.y)) < DRAG_THRESHOLD {
            return;
        }
        drag.moved = true;
        let (b, a) = (drag.button, drag.area);
        let dx = delta.x.clamp(a.left() - b.left(), (a.right() - b.right()).max(a.left() - b.left()));
        let dy = delta.y.clamp(a.top() - b.top(), (a.bottom() - b.bottom()).max(a.top() - b.top()));
        self.files_offsets.insert(drag.pane, drag.offset + point(dx, dy));
        cx.notify();
    }
}

/// A document on the viewer's stage: it fills the stage and scrolls itself.
fn document_stage(key: &str, document: &Document) -> AnyElement {
    let sheet = || {
        div()
            .size_full()
            .rounded(px(6.))
            .bg(rgb(0x191919))
    };
    match document {
        Document::Markdown(text) => sheet()
            .id("markdown-document")
            .overflow_y_scroll()
            .child(
                div()
                    .max_w(px(860.))
                    .mx_auto()
                    .px(px(28.))
                    .py(px(20.))
                    .child(markdown(SharedString::from(format!("file-{key}")), text.clone())),
            )
            .into_any_element(),
        Document::Text(state) => sheet()
            .px(px(16.))
            .py(px(12.))
            .font_family(crate::terminal::FAMILY)
            .text_size(px(13.))
            .child(selectable_text(state).size_full())
            .into_any_element(),
        #[cfg(not(web_view))]
        Document::Browser(path) => {
            let path = path.clone();
            empty_state(LucideIcon::Globe, "Interactive preview")
                .action(Button::new("open-preview").label("Open in browser").on_click(move |_, _, cx| {
                    if let Ok(url) = reqwest::Url::from_file_path(path.as_ref()) {
                        cx.open_url(url.as_str());
                    }
                }))
                .into_any_element()
        }
        Document::Page(page) => match page.failure() {
            Some(reason) => empty_state(LucideIcon::File, "Could not show this page")
                .description(format!("{reason} Save this file to open it locally."))
                .into_any_element(),
            None => sheet().overflow_hidden().child(page.element()).into_any_element(),
        },
    }
}

const INLINE_IMAGE: &str = "inline-image:";

/// Whether the viewer shows an inline image rather than a session file.
pub(super) fn is_inline_image(key: &str) -> bool {
    key.starts_with(INLINE_IMAGE)
}

pub(crate) struct PreviewReady {
    pub file: String,
    pub image: Arc<Image>,
    /// Width and height in pixels.
    pub size: (u32, u32),
}
impl gpui::EventEmitter<PreviewReady> for Pane {}

pub(crate) struct DocumentReady {
    pub file: String,
    pub content: DocumentContent,
}
impl gpui::EventEmitter<DocumentReady> for Pane {}

#[cfg(test)]
mod tests {
    use super::format_time;

    #[test]
    fn stored_times_show_in_the_display_timezone() {
        let zone = chrono::FixedOffset::east_opt(8 * 60 * 60).unwrap();
        assert_eq!(
            format_time("2026-11-30T05:04:59.000Z", &zone),
            "2026-11-30 13:04"
        );
        assert_eq!(
            format_time("2026-11-30T20:30:00Z", &zone),
            "2026-12-01 04:30"
        );
        // An offset already in the value is respected.
        assert_eq!(
            format_time("2026-11-30T05:04:00+01:00", &zone),
            "2026-11-30 12:04"
        );
        assert_eq!(format_time("not a time", &zone), "not a time");
    }
}

#[cfg(all(test, feature = "ui-tests"))]
mod ui_test {
    use super::*;
    use crate::prefs::{Preferences, ShellProfile};
    use image::{Delay, Frame, Rgba, RgbaImage, codecs::gif::GifEncoder};
    use std::time::Duration;

    fn make_two_frame_gif() -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut bytes);
            let red = RgbaImage::from_pixel(32, 32, Rgba([220, 30, 30, 255]));
            let blue = RgbaImage::from_pixel(32, 32, Rgba([30, 80, 230, 255]));
            encoder
                .encode_frame(Frame::from_parts(
                    red,
                    0,
                    0,
                    Delay::from_numer_denom_ms(120, 1),
                ))
                .unwrap();
            encoder
                .encode_frame(Frame::from_parts(
                    blue,
                    0,
                    0,
                    Delay::from_numer_denom_ms(120, 1),
                ))
                .unwrap();
        }
        bytes
    }

    #[core::prelude::v1::test]
    fn animated_gif_advances_frames_in_file_viewer() -> anyhow::Result<()> {
        let mut test = HeadlessAppContext::with_platform(
            gpui_platform::current_platform(true).text_system(),
            Arc::new(gpui::icons::LucideAssetSource::new()),
            gpui_platform::current_headless_renderer,
        );
        test.update(|cx| {
            // Animated GIFs pause when reduce_motion is enabled; test normal playback.
            cx.set_reduce_motion(false);
            crate::init(cx);
            cx.set_global(crate::hub::Hub {
                bridge: None,
                prefs: Some(Preferences {
                    sound: false,
                    notifications: NotificationLevel::Off,
                    profiles: vec![ShellProfile {
                        id: "sh".into(),
                        name: "Local shell".into(),
                        executable: "/bin/sh".into(),
                        args: vec![],
                    }],
                    ..Default::default()
                }),
                accounts: Value::Null,
                error: String::new(),
            });
        });

        let (bridge, _commands) = Bridge::recording();
        let window = test.open_window(size(px(640.), px(480.)), |w, cx| {
            cx.new(|cx| {
                let mut s = Workspace::new(false, w, cx);
                s.traffic_lights = false;
                s.bridge = Some(bridge);
                s
            })
        })?;

        let gif_bytes = make_two_frame_gif();
        let gif_image = Arc::new(Image::from_bytes(ImageFormat::Gif, gif_bytes));

        test.update_window(window.into(), |root, w, cx| {
            w.activate_window();
            root.downcast::<Workspace>().unwrap().update(cx, |s, cx| {
                s.event(
                    json!({
                        "event": "opened",
                        "pane": 1,
                        "window": s.id,
                        "title": "gif-test",
                        "tool": "codex",
                        "server": "http://127.0.0.1:6620",
                        "sessionKey": "http://127.0.0.1:6620\0t1\0s1"
                    }),
                    w,
                    cx,
                );
                s.event(
                    json!({
                        "event": "files",
                        "pane": 1,
                        "files": [{
                            "id": "0123456789abcdef0123456789abcdef",
                            "name": "demo.gif",
                            "createdAt": "2026-12-26T00:00:00Z",
                            "size": 256,
                            "mediaType": "image/gif",
                            "source": "published"
                        }]
                    }),
                    w,
                    cx,
                );
                s.files.preview_id = Some("0123456789abcdef0123456789abcdef".into());
                s.set_preview(Some((gif_image.clone(), (32, 32))));
                cx.notify();
            });
        })?;

        let draw = |test: &mut HeadlessAppContext| -> anyhow::Result<()> {
            test.run_until_parked();
            test.update_window(window.into(), |_, w, cx| w.draw(cx).clear(cx))?;
            Ok(())
        };

        // Trigger the asset load, let the background decoder finish, and paint frame 0 (red).
        draw(&mut test)?;
        draw(&mut test)?;
        let first = test.capture_screenshot(window.into())?;
        let center_pixel = |img: &image::RgbaImage| -> Rgba<u8> {
            *img.get_pixel(img.width() / 2, img.height() / 2)
        };
        let p0 = center_pixel(&first);
        assert!(
            p0[0] > 180 && p0[2] < 80,
            "expected frame 0 to be red, got {p0:?}"
        );

        // Wait past the 120ms frame delay and redraw; frame 1 (blue) must now render.
        std::thread::sleep(Duration::from_millis(160));
        draw(&mut test)?;
        let second = test.capture_screenshot(window.into())?;
        let p1 = center_pixel(&second);
        assert!(
            p1[2] > 180 && p1[0] < 80,
            "expected frame 1 to advance to blue, got {p1:?}"
        );

        // Wait past frame 1's 120ms delay and redraw; animation must loop back to frame 0 (red).
        std::thread::sleep(Duration::from_millis(160));
        draw(&mut test)?;
        let third = test.capture_screenshot(window.into())?;
        let p2 = center_pixel(&third);
        assert!(
            p2[0] > 180 && p2[2] < 80,
            "expected animation to loop back to red, got {p2:?}"
        );

        test.update_window(window.into(), |_, w, _| w.remove_window())?;
        test.run_until_parked();
        Ok(())
    }
}
