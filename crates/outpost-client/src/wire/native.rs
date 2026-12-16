use super::*;
use futures_util::{SinkExt, StreamExt};
pub(crate) use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::{
    client::IntoClientRequest,
    http::{HeaderValue, header::ORIGIN},
    protocol::WebSocketConfig,
};

const CLOSE_GRACE: Duration = Duration::from_secs(5);

/// One WebSocket attempt: connect, then carry frames both ways until either side ends.
pub(crate) async fn run_wire(
    url: String,
    origin: String,
    headers: Option<reqwest::header::HeaderMap>,
    max_message: usize,
    report: impl Fn(WireEvent) + Clone + Send + 'static,
    mut frames: mpsc::UnboundedReceiver<Message>,
    buffered: Arc<AtomicUsize>,
) {
    let Ok(mut request) = url.into_client_request() else {
        return report(WireEvent::Closed(1006, String::new()));
    };
    let routed = headers
        .as_ref()
        .is_some_and(|h| h.contains_key(outpost_protocol::auth::SERVER_HEADER));
    if let Some(headers) = headers {
        request.headers_mut().extend(headers);
    }
    if let Ok(origin) = HeaderValue::from_str(&origin) {
        request.headers_mut().insert(ORIGIN, origin);
    }
    let config = WebSocketConfig::default()
        .max_message_size(Some(max_message))
        .max_frame_size(Some(max_message));
    // A redirect is a failed upgrade: it is never followed. Disable Nagle so
    // interactive keystrokes do not stall on Windows's 200ms delayed ACK.
    let socket = match tokio_tungstenite::connect_async_with_config(request, Some(config), true)
        .await
    {
        Ok((socket, _)) => socket,
        // A retry with the same login and policy revision cannot fix an
        // admission rejection. Keep retrying transient failures, including 503.
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) if routed => {
            let event = match response.status().as_u16() {
                401 => WireEvent::Rejected(CloseReason::Expired, "Sign in to the Gateway again."),
                403 | 412 => WireEvent::Rejected(
                    CloseReason::Unavailable,
                    "Refresh your server list and review Gateway access.",
                ),
                426 => WireEvent::Rejected(
                    CloseReason::Outdated,
                    "Update Outpost before reconnecting.",
                ),
                _ => WireEvent::Closed(1006, String::new()),
            };
            return report(event);
        }
        Err(_) => return report(WireEvent::Closed(1006, String::new())),
    };
    report(WireEvent::Opened);
    let (mut sink, mut stream) = socket.split();
    let write = async {
        while let Some(frame) = frames.recv().await {
            let length = frame.len();
            if sink.send(frame).await.is_err() {
                // The reader reports how the connection ended.
                return std::future::pending().await;
            }
            buffered.fetch_sub(length, Ordering::SeqCst);
        }
        // The pane let go of this attempt.
        let _ = tokio::time::timeout(CLOSE_GRACE, sink.close()).await;
    };
    let read = async {
        let mut closed = (1006, String::new());
        while let Some(Ok(message)) = stream.next().await {
            match message {
                Message::Text(text) => report(WireEvent::Text(text.as_str().to_owned())),
                Message::Binary(bytes) => report(WireEvent::Binary(bytes)),
                Message::Close(Some(frame)) => {
                    closed = (frame.code.into(), frame.reason.as_str().to_owned())
                }
                Message::Close(None) => closed = (1005, String::new()),
                Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
            }
        }
        closed
    };
    tokio::select! {
        () = write => {}
        (code, reason) = read => report(WireEvent::Closed(code, reason)),
    }
}
