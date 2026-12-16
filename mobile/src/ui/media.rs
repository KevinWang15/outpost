//! The enlarged view retains the original bytes even if the terminal scrolls.
use super::terminal::ImageState;
use super::*;

#[derive(Clone)]
pub(super) struct Photo {
    pub bitmap: Bitmap,
    pub data: bytes::Bytes,
    pub mime: String,
}

impl Phone {
    pub(super) fn open_photo(
        &mut self,
        at: Point<Pixels>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(cell) = self.cell_at(at) else {
            return false;
        };
        let Some(tile) = outpost_vt::inline_image::image_tile_at(
            self.screen.viewer.term(),
            cell.line,
            cell.column.0,
        ) else {
            return false;
        };
        let photo = match self.images.get(&tile.id) {
            Some(ImageState::Ready(photo)) => photo.clone(),
            _ if self.page == Page::Preview && tile.id == crate::replay::IMAGE_ID => Photo {
                bitmap: self.logo.clone(),
                data: bytes::Bytes::from_static(include_bytes!(
                    "../../../public/apple-touch-icon.png"
                )),
                mime: "image/png".into(),
            },
            _ => return false,
        };
        self.set_tool(Tool::None, w, cx);
        self.photo = Some(photo);
        self.page = Page::Image;
        cx.notify();
        true
    }
    pub(super) fn close_photo(&mut self, cx: &mut Context<Self>) {
        self.photo = None;
        self.notice = None;
        self.page = if self.selected.is_some() {
            Page::Terminal
        } else {
            Page::Preview
        };
        cx.notify()
    }
    pub(super) fn photo_view(&self, cx: &mut Context<Self>) -> Div {
        let photo = self.photo.as_ref().expect("inline image");
        self.panel("Image", cx)
            .child(
                div().flex_1().min_h_0().child(
                    mobile::zoomable_view("inline-photo")
                        .max_zoom(8.)
                        .controls(true)
                        .child(
                            img(photo.bitmap.0.clone())
                                .size_full()
                                .object_fit(ObjectFit::Contain),
                        ),
                ),
            )
            .when(self.platform.is_some_and(|p| p.document.is_some()), |d| {
                d.child(
                    controls::row("save-photo", LucideIcon::Download, "Save image")
                        .on_click(cx.listener(|s, _, _, cx| s.save_photo(cx))),
                )
            })
    }
    fn save_photo(&mut self, cx: &mut Context<Self>) {
        let Some(photo) = self.photo.clone() else {
            return;
        };
        let name = match photo.mime.as_str() {
            "image/jpeg" => "image.jpg",
            "image/gif" => "image.gif",
            "image/webp" => "image.webp",
            _ => "image.png",
        };
        #[cfg(target_family = "wasm")]
        {
            self.notice = outpost_client::browser::files::save_bytes(name, &photo.data)
                .err()
                .map(|e| e.message);
            cx.notify()
        }
        #[cfg(not(target_family = "wasm"))]
        {
            let Some(platform) = self.platform else {
                return;
            };
            let Some(export) = platform.document else {
                return;
            };
            if self.files.task.is_some() {
                return;
            }
            self.files.task = Some(cx.spawn(async move |this, cx| {
                let staged = cx
                    .background_executor()
                    .spawn(async move {
                        let dir = super::transfer::staging::stage(platform)?;
                        let path = dir.path().join(name);
                        std::fs::write(&path, photo.data)?;
                        Ok::<_, outpost_client::ServiceError>((dir, path))
                    })
                    .await;
                let error = match staged {
                    Ok((_dir, path)) => cx
                        .update(|cx| {
                            export(Document::Export, path.to_string_lossy().into_owned(), cx)
                        })
                        .await
                        .err(),
                    Err(e) => Some(e.message),
                };
                let _ = this.update(cx, |s, cx| {
                    s.files.task = None;
                    if s.page == Page::Image {
                        s.notice = error
                    }
                    cx.notify()
                });
            }));
        }
    }
}
