//! The browser owns the WebSocket. Ordering, protocol, acknowledgements and
//! reconnects remain in the same pane task as on native platforms.
use super::*;
use crate::{browser::endpoint, error::Result};
pub(crate) use tungstenite::Message;
use wasm_bindgen::{JsCast, closure::Closure};
use web_sys::{BinaryType, CloseEvent, MessageEvent, WebSocket};

struct Connection(WebSocket);
impl Drop for Connection {
    fn drop(&mut self) {
        self.0.set_onopen(None);
        self.0.set_onmessage(None);
        self.0.set_onclose(None);
        let _ = self.0.close();
    }
}

// Browser WebSockets can't supply authorization or Gateway routing
// headers. Hand them to the same-origin dev proxy for this one upgrade.
async fn connect(
    url: &str,
    origin: &str,
    headers: Option<reqwest::header::HeaderMap>,
) -> Result<Connection> {
    let failed = || ServiceError::new("Could not open the connection.");
    let remote = url::Url::parse(url).map_err(|_| failed())?;
    let path = &remote[url::Position::BeforePath..];
    let mut local = url::Url::parse(&endpoint(origin, path)?).map_err(|_| failed())?;
    local
        .set_scheme(if local.scheme() == "https" {
            "wss"
        } else {
            "ws"
        })
        .map_err(|_| failed())?;
    if let Some(headers) = headers {
        let ticket = reqwest::Client::new()
            .post(endpoint(origin, "/__outpost/upgrade")?)
            .headers(headers)
            .header("x-outpost-request", "1")
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|_| failed())?
            .text()
            .await
            .map_err(|_| failed())?;
        local.query_pairs_mut().append_pair("_upgrade", &ticket);
    }
    WebSocket::new(local.as_str())
        .map(Connection)
        .map_err(|_| failed())
}

pub(crate) async fn run_wire(
    url: String,
    origin: String,
    headers: Option<reqwest::header::HeaderMap>,
    max_message: usize,
    report: impl Fn(WireEvent) + Clone + Send + 'static,
    mut frames: mpsc::UnboundedReceiver<Message>,
    buffered: Arc<AtomicUsize>,
) {
    let Ok(connection) = connect(&url, &origin, headers).await else {
        return report(WireEvent::Closed(1006, String::new()));
    };
    let ws = &connection.0;
    ws.set_binary_type(BinaryType::Arraybuffer);
    let opened = Closure::<dyn Fn()>::new({
        let report = report.clone();
        move || report(WireEvent::Opened)
    });
    let received = Closure::<dyn Fn(MessageEvent)>::new({
        let report = report.clone();
        let ws = ws.clone();
        move |event: MessageEvent| {
            let data = event.data();
            if let Some(text) = data.as_string().filter(|s| s.len() <= max_message) {
                report(WireEvent::Text(text));
            } else if let Some(bytes) = data.dyn_ref::<js_sys::ArrayBuffer>()
                && bytes.byte_length() as usize <= max_message
            {
                report(WireEvent::Binary(
                    js_sys::Uint8Array::new(bytes).to_vec().into(),
                ));
            } else {
                let _ = ws.close();
            }
        }
    });
    let closed = Closure::<dyn Fn(CloseEvent)>::new({
        let report = report.clone();
        move |event: CloseEvent| report(WireEvent::Closed(event.code(), event.reason()))
    });
    ws.set_onopen(Some(opened.as_ref().unchecked_ref()));
    ws.set_onmessage(Some(received.as_ref().unchecked_ref()));
    ws.set_onclose(Some(closed.as_ref().unchecked_ref()));
    while let Some(frame) = frames.recv().await {
        let len = frame.len();
        let sent = match frame {
            Message::Binary(data) => ws.send_with_u8_array(&data),
            Message::Text(text) => ws.send_with_str(text.as_str()),
            _ => unreachable!("only data frames are queued"),
        };
        if sent.is_err() || ws.buffered_amount() as usize > MAX_INPUT_QUEUE {
            return report(WireEvent::Closed(1006, String::new()));
        }
        buffered.fetch_sub(len, Ordering::SeqCst);
    }
}
