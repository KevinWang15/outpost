//! Browser executor and offline fixtures. Live connections use the shared client.
use crate::{
    account::Account,
    replay::{Example, PROMPT},
    sample,
};
use bytes::Bytes;
use outpost_client::{
    Outbox, ServiceError, ServiceEvent, api::Call, error::Result, types::BoxFuture,
};
use outpost_protocol::files::PreviewKind;
use serde_json::{Value, json};

fn unavailable() -> ServiceError {
    ServiceError::new("This action needs a connected device. The browser preview is offline.")
}

// Schedule jobs on the browser event loop. Dropping the receiver detaches the job.
pub(crate) struct Tasks;
impl Tasks {
    pub fn current() -> Self {
        Self
    }
    pub fn spawn<F: Future + 'static>(&self, job: F) -> tokio::sync::oneshot::Receiver<F::Output> {
        outpost_client::runtime::spawn(job)
    }
}

impl Account {
    pub(crate) fn is_sample(&self) -> bool {
        self.server() == sample::ORIGIN
    }
}

pub(crate) fn sample_request(call: Call) -> Result<Option<Value>> {
    match call.get_path() {
        Some(path) if path.ends_with("/todo") => Ok(Some(json!(sample::notes()))),
        Some(path) if path.ends_with("/session-options") => Ok(Some(json!({
            "tools":["codex","claude","opencode"], "missing":[],
            "proxies":[{"id":"a".repeat(32),"name":"Office"}],
            "providers":[
                {"id":"b".repeat(32),"name":"Development","api":"openai-responses"},
                {"id":"c".repeat(32),"name":"Staging","api":"anthropic"}
            ]
        }))),
        _ => Err(unavailable()),
    }
}

/// Feed the real viewer through its normal event queue. Input is only echoed.
pub(crate) struct Sample(pub Outbox);
impl Sample {
    pub fn open(&self) {
        self.0.emit("opened", json!({"pane":1}));
        self.reconnect(1);
    }
    pub fn reconnect(&self, pane: u64) {
        self.0.emit(
            "connection",
            json!({"pane":pane, "state":{"kind":"connected"}}),
        );
        for part in Example::Compact.checkpoint() {
            self.0.send(ServiceEvent::Checkpoint { pane, part });
        }
        for text in Example::Compact.frames() {
            self.0.send(ServiceEvent::Output {
                pane,
                data: Bytes::from_static(text.as_bytes()),
            });
        }
    }
    pub fn input(&self, pane: u64, data: Bytes) {
        let data = match &data[..] {
            b"\r" => Bytes::from(format!("\r\n{PROMPT}")),
            b"\x7f" => Bytes::from_static(b"\x08 \x08"),
            _ => data,
        };
        self.0.send(ServiceEvent::Output { pane, data });
    }
    pub fn handle(&self, command: Value) -> BoxFuture<Result<()>> {
        let pane = 1;
        match command["op"].as_str() {
            Some("submit") => {
                let text = command["text"].as_str().unwrap_or_default();
                self.0.send(ServiceEvent::Output {
                    pane,
                    data: format!("{}\r\n{PROMPT}", text.replace('\n', "\r\n")).into(),
                });
                self.0.emit("submitted", json!({"pane":pane,"text":text}));
            }
            Some("clear") => self.0.send(ServiceEvent::Clear { pane }),
            Some("files") => self
                .0
                .emit("files", json!({"pane":pane,"files":sample::files()})),
            Some("preview") => {
                let file = &command["file"];
                let (kind, mime, data) = if file["mediaType"] == "image/png" {
                    (
                        PreviewKind::Image,
                        "image/png",
                        Bytes::from_static(include_bytes!("../../public/apple-touch-icon.png")),
                    )
                } else {
                    (
                        PreviewKind::Markdown,
                        "text/markdown",
                        Bytes::from_static(
                            b"# Build report\n\nAll three terminal checks passed.\n",
                        ),
                    )
                };
                self.0.send(ServiceEvent::Preview {
                    pane,
                    id: file["id"].as_str().unwrap().into(),
                    kind,
                    mime: mime.into(),
                    data,
                })
            }
            Some("deleteFile" | "deleteFiles") => return Box::pin(async { Err(unavailable()) }),
            Some("inlineImage") => self.0.send(ServiceEvent::InlineImage {
                pane,
                id: crate::replay::IMAGE_ID.into(),
                mime: "image/png".into(),
                data: Bytes::from_static(include_bytes!("../../public/apple-touch-icon.png")),
            }),
            _ => {}
        }
        Box::pin(async { Ok(()) })
    }
}
