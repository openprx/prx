//! Chrome DevTools Protocol (CDP) WebSocket client actor for live screencast
//! streaming and mouse/keyboard/navigation passthrough.

use super::types::{BrowserLiveError, BrowserWsServerEvent};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message as WsMessage;

const CDP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const CDP_CHANNEL_CAPACITY: usize = 256;

/// Commands routed from `BrowserLiveHub` to the session's CDP WebSocket actor.
pub enum CdpCommand {
    StartScreencast {
        max_width: u32,
        max_height: u32,
    },
    StopScreencast,
    Navigate {
        url: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Reload {
        reply: oneshot::Sender<Result<(), String>>,
    },
    Back {
        reply: oneshot::Sender<Result<(), String>>,
    },
    Forward {
        reply: oneshot::Sender<Result<(), String>>,
    },
    Mouse {
        event: String,
        x: f64,
        y: f64,
        button: Option<String>,
        click_count: Option<u32>,
        delta_x: Option<f64>,
        delta_y: Option<f64>,
    },
    Key {
        event: String,
        key: String,
        code: Option<String>,
        text: Option<String>,
        modifiers: Option<u32>,
    },
    Evaluate {
        expression: String,
        reply: oneshot::Sender<Result<Value, String>>,
    },
    Close,
}

/// Callback hooks allowing the CDP actor to sync page metadata and disconnect
/// state back into the owning session entry.
pub trait CdpSessionSink: Send + Sync + 'static {
    fn current_url_and_title(&self) -> (String, String);
    fn update_page_info(&self, url: Option<String>, title: Option<String>);
    fn mark_disconnected(&self, message: String);
}

enum PendingReply {
    Simple(oneshot::Sender<Result<(), String>>),
    HistoryMove {
        delta: isize,
        reply: oneshot::Sender<Result<(), String>>,
    },
    TitleFetch,
    Evaluate(oneshot::Sender<Result<Value, String>>),
}

/// Connect to the Chrome DevTools page target and spawn its background driver.
pub async fn spawn_cdp_actor(
    ws_url: &str,
    events_tx: broadcast::Sender<BrowserWsServerEvent>,
    sink: Arc<dyn CdpSessionSink>,
) -> Result<(mpsc::Sender<CdpCommand>, tokio::task::JoinHandle<()>), BrowserLiveError> {
    let connect_result = tokio::time::timeout(CDP_CONNECT_TIMEOUT, tokio_tungstenite::connect_async(ws_url))
        .await
        .map_err(|_| BrowserLiveError::CdpFailed("timed out connecting to CDP WebSocket".to_owned()))?
        .map_err(|err| BrowserLiveError::CdpFailed(format!("CDP WebSocket connection failed: {err}")))?;

    let (ws_stream, _) = connect_result;
    let (mut ws_sink, mut ws_reader) = ws_stream.split();

    // Enable Page domain immediately so navigation and screencast events flow.
    let enable_msg = json!({
        "id": 1u64,
        "method": "Page.enable",
        "params": {}
    })
    .to_string();
    ws_sink
        .send(WsMessage::Text(enable_msg.into()))
        .await
        .map_err(|err| BrowserLiveError::CdpFailed(format!("failed to send Page.enable: {err}")))?;

    let (cmd_tx, mut cmd_rx) = mpsc::channel::<CdpCommand>(CDP_CHANNEL_CAPACITY);

    let handle = tokio::spawn(async move {
        let mut next_id: u64 = 2;
        let mut pending: HashMap<u64, PendingReply> = HashMap::new();
        let mut closed_cleanly = false;

        loop {
            tokio::select! {
                cmd = cmd_rx.recv() => {
                    let Some(cmd) = cmd else {
                        closed_cleanly = true;
                        break;
                    };
                    match cmd {
                        CdpCommand::StartScreencast { max_width, max_height } => {
                            let id = alloc_id(&mut next_id);
                            let payload = json!({
                                "id": id,
                                "method": "Page.startScreencast",
                                "params": {
                                    "format": "jpeg",
                                    "quality": 65,
                                    "maxWidth": max_width,
                                    "maxHeight": max_height,
                                    "everyNthFrame": 1,
                                }
                            });
                            if send_json(&mut ws_sink, &payload).await.is_err() {
                                break;
                            }
                        }
                        CdpCommand::StopScreencast => {
                            let id = alloc_id(&mut next_id);
                            let payload = json!({
                                "id": id,
                                "method": "Page.stopScreencast",
                                "params": {}
                            });
                            if send_json(&mut ws_sink, &payload).await.is_err() {
                                break;
                            }
                        }
                        CdpCommand::Navigate { url, reply } => {
                            let id = alloc_id(&mut next_id);
                            pending.insert(id, PendingReply::Simple(reply));
                            let payload = json!({
                                "id": id,
                                "method": "Page.navigate",
                                "params": { "url": url }
                            });
                            if send_json(&mut ws_sink, &payload).await.is_err() {
                                if let Some(PendingReply::Simple(tx)) = pending.remove(&id) {
                                    let _ = tx.send(Err("CDP connection lost".to_owned()));
                                }
                                break;
                            }
                        }
                        CdpCommand::Reload { reply } => {
                            let id = alloc_id(&mut next_id);
                            pending.insert(id, PendingReply::Simple(reply));
                            let payload = json!({
                                "id": id,
                                "method": "Page.reload",
                                "params": {}
                            });
                            if send_json(&mut ws_sink, &payload).await.is_err() {
                                if let Some(PendingReply::Simple(tx)) = pending.remove(&id) {
                                    let _ = tx.send(Err("CDP connection lost".to_owned()));
                                }
                                break;
                            }
                        }
                        CdpCommand::Back { reply } => {
                            let id = alloc_id(&mut next_id);
                            pending.insert(id, PendingReply::HistoryMove { delta: -1, reply });
                            let payload = json!({
                                "id": id,
                                "method": "Page.getNavigationHistory",
                                "params": {}
                            });
                            if send_json(&mut ws_sink, &payload).await.is_err() {
                                if let Some(PendingReply::HistoryMove { reply: tx, .. }) = pending.remove(&id) {
                                    let _ = tx.send(Err("CDP connection lost".to_owned()));
                                }
                                break;
                            }
                        }
                        CdpCommand::Forward { reply } => {
                            let id = alloc_id(&mut next_id);
                            pending.insert(id, PendingReply::HistoryMove { delta: 1, reply });
                            let payload = json!({
                                "id": id,
                                "method": "Page.getNavigationHistory",
                                "params": {}
                            });
                            if send_json(&mut ws_sink, &payload).await.is_err() {
                                if let Some(PendingReply::HistoryMove { reply: tx, .. }) = pending.remove(&id) {
                                    let _ = tx.send(Err("CDP connection lost".to_owned()));
                                }
                                break;
                            }
                        }
                        CdpCommand::Mouse {
                            event,
                            x,
                            y,
                            button,
                            click_count,
                            delta_x,
                            delta_y,
                        } => {
                            if let Some(params) = build_mouse_params(
                                &event,
                                x,
                                y,
                                button.as_deref(),
                                click_count,
                                delta_x,
                                delta_y,
                            ) {
                                let id = alloc_id(&mut next_id);
                                let payload = json!({
                                    "id": id,
                                    "method": "Input.dispatchMouseEvent",
                                    "params": params,
                                });
                                if send_json(&mut ws_sink, &payload).await.is_err() {
                                    break;
                                }
                            }
                        }
                        CdpCommand::Key {
                            event,
                            key,
                            code,
                            text,
                            modifiers,
                        } => {
                            if let Some(params) = build_key_params(
                                &event,
                                &key,
                                code.as_deref(),
                                text.as_deref(),
                                modifiers,
                            ) {
                                let id = alloc_id(&mut next_id);
                                let payload = json!({
                                    "id": id,
                                    "method": "Input.dispatchKeyEvent",
                                    "params": params,
                                });
                                if send_json(&mut ws_sink, &payload).await.is_err() {
                                    break;
                                }
                            }
                        }
                        CdpCommand::Evaluate { expression, reply } => {
                            let id = alloc_id(&mut next_id);
                            pending.insert(id, PendingReply::Evaluate(reply));
                            let payload = json!({
                                "id": id,
                                "method": "Runtime.evaluate",
                                "params": {
                                    "expression": expression,
                                    "returnByValue": true,
                                    "awaitPromise": false,
                                }
                            });
                            if send_json(&mut ws_sink, &payload).await.is_err() {
                                if let Some(PendingReply::Evaluate(tx)) = pending.remove(&id) {
                                    let _ = tx.send(Err("CDP connection lost".to_owned()));
                                }
                                break;
                            }
                        }
                        CdpCommand::Close => {
                            let id = alloc_id(&mut next_id);
                            let stop_payload = json!({
                                "id": id,
                                "method": "Page.stopScreencast",
                                "params": {}
                            });
                            let _ = send_json(&mut ws_sink, &stop_payload).await;
                            let _ = ws_sink.send(WsMessage::Close(None)).await;
                            closed_cleanly = true;
                            break;
                        }
                    }
                }
                ws_msg = ws_reader.next() => {
                    let Some(Ok(message)) = ws_msg else {
                        break;
                    };
                    match message {
                        WsMessage::Text(text) => {
                            if let Ok(value) = serde_json::from_str::<Value>(text.as_ref()) {
                                if !handle_cdp_message(
                                    value,
                                    &mut next_id,
                                    &mut pending,
                                    &mut ws_sink,
                                    &events_tx,
                                    sink.as_ref(),
                                )
                                .await
                                {
                                    break;
                                }
                            }
                        }
                        WsMessage::Ping(bytes) => {
                            if ws_sink.send(WsMessage::Pong(bytes)).await.is_err() {
                                break;
                            }
                        }
                        WsMessage::Close(_) => break,
                        WsMessage::Binary(_) | WsMessage::Pong(_) | WsMessage::Frame(_) => {}
                    }
                }
            }
        }

        for (_, waiter) in pending.drain() {
            match waiter {
                PendingReply::Simple(tx) | PendingReply::HistoryMove { reply: tx, .. } => {
                    let _ = tx.send(Err("CDP connection closed".to_owned()));
                }
                PendingReply::TitleFetch => {}
                PendingReply::Evaluate(tx) => {
                    let _ = tx.send(Err("CDP connection closed".to_owned()));
                }
            }
        }

        if !closed_cleanly {
            sink.mark_disconnected("CDP connection closed".to_owned());
        }
    });

    Ok((cmd_tx, handle))
}

async fn handle_cdp_message<S>(
    value: Value,
    next_id: &mut u64,
    pending: &mut HashMap<u64, PendingReply>,
    ws_sink: &mut S,
    events_tx: &broadcast::Sender<BrowserWsServerEvent>,
    sink: &dyn CdpSessionSink,
) -> bool
where
    S: SinkExt<WsMessage> + Unpin,
{
    if let Some(reply_id) = value.get("id").and_then(Value::as_u64) {
        if let Some(waiter) = pending.remove(&reply_id) {
            let error_msg = value
                .get("error")
                .and_then(|err| err.get("message"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            match waiter {
                PendingReply::Simple(tx) => {
                    let res = error_msg.map_or(Ok(()), Err);
                    let _ = tx.send(res);
                }
                PendingReply::HistoryMove { delta, reply } => {
                    if let Some(err) = error_msg {
                        let _ = reply.send(Err(err));
                        return true;
                    }
                    let result = value.get("result");
                    let current_index = result
                        .and_then(|r| r.get("currentIndex"))
                        .and_then(Value::as_i64)
                        .unwrap_or(-1);
                    let entries = result.and_then(|r| r.get("entries")).and_then(Value::as_array);
                    let target_index = current_index.saturating_add(delta as i64);
                    let target_entry =
                        entries.and_then(|arr| usize::try_from(target_index).ok().and_then(|idx| arr.get(idx)));
                    let Some(entry) = target_entry else {
                        let _ = reply.send(Ok(()));
                        return true;
                    };
                    let Some(entry_id) = entry.get("id").and_then(Value::as_i64) else {
                        let _ = reply.send(Ok(()));
                        return true;
                    };
                    let entry_url = entry.get("url").and_then(Value::as_str).map(ToOwned::to_owned);
                    let entry_title = entry.get("title").and_then(Value::as_str).map(ToOwned::to_owned);
                    sink.update_page_info(entry_url, entry_title);
                    let nav_id = alloc_id(next_id);
                    pending.insert(nav_id, PendingReply::Simple(reply));
                    let nav_payload = json!({
                        "id": nav_id,
                        "method": "Page.navigateToHistoryEntry",
                        "params": { "entryId": entry_id }
                    });
                    if send_json(ws_sink, &nav_payload).await.is_err() {
                        if let Some(PendingReply::Simple(tx)) = pending.remove(&nav_id) {
                            let _ = tx.send(Err("CDP connection lost".to_owned()));
                        }
                        return false;
                    }
                }
                PendingReply::TitleFetch => {
                    if error_msg.is_none() {
                        if let Some(title) = value
                            .get("result")
                            .and_then(|r| r.get("result"))
                            .and_then(|r| r.get("value"))
                            .and_then(Value::as_str)
                        {
                            sink.update_page_info(None, Some(title.to_owned()));
                        }
                    }
                }
                PendingReply::Evaluate(tx) => {
                    if let Some(err) = error_msg {
                        let _ = tx.send(Err(err));
                        return true;
                    }
                    if let Some(exc) = value
                        .get("result")
                        .and_then(|r| r.get("exceptionDetails"))
                        .and_then(|d| d.get("text"))
                        .and_then(Value::as_str)
                    {
                        let _ = tx.send(Err(exc.to_owned()));
                        return true;
                    }
                    let eval_value = value
                        .get("result")
                        .and_then(|r| r.get("result"))
                        .and_then(|r| r.get("value"))
                        .cloned()
                        .unwrap_or(Value::Null);
                    let _ = tx.send(Ok(eval_value));
                }
            }
        }
        return true;
    }

    let Some(method) = value.get("method").and_then(Value::as_str) else {
        return true;
    };
    let params = value.get("params");

    match method {
        "Page.screencastFrame" => {
            let Some(params) = params else {
                return true;
            };
            if let Some(session_id) = params.get("sessionId").and_then(Value::as_i64) {
                let ack_id = alloc_id(next_id);
                let ack = json!({
                    "id": ack_id,
                    "method": "Page.screencastFrameAck",
                    "params": { "sessionId": session_id }
                });
                if send_json(ws_sink, &ack).await.is_err() {
                    return false;
                }
            }
            if let Some(data) = params.get("data").and_then(Value::as_str) {
                let meta = params.get("metadata");
                let width = meta
                    .and_then(|m| m.get("deviceWidth"))
                    .and_then(Value::as_f64)
                    .map(|v| v.max(0.0) as u32)
                    .unwrap_or(0);
                let height = meta
                    .and_then(|m| m.get("deviceHeight"))
                    .and_then(Value::as_f64)
                    .map(|v| v.max(0.0) as u32)
                    .unwrap_or(0);
                let (url, title) = sink.current_url_and_title();
                let _ = events_tx.send(BrowserWsServerEvent::Frame {
                    data: data.to_owned(),
                    width,
                    height,
                    url: (!url.is_empty()).then_some(url),
                    title: (!title.is_empty()).then_some(title),
                });
            }
        }
        "Page.frameNavigated" => {
            if let Some(frame) = params.and_then(|p| p.get("frame")) {
                // Only track top-level frame navigations (no parentId).
                let is_top_level = frame.get("parentId").is_none_or(Value::is_null);
                if is_top_level {
                    let url = frame.get("url").and_then(Value::as_str).map(ToOwned::to_owned);
                    sink.update_page_info(url, None);
                    request_document_title(next_id, pending, ws_sink).await;
                }
            }
        }
        "Page.navigatedWithinDocument" => {
            if let Some(url) = params.and_then(|p| p.get("url")).and_then(Value::as_str) {
                sink.update_page_info(Some(url.to_owned()), None);
                request_document_title(next_id, pending, ws_sink).await;
            }
        }
        "Page.loadEventFired" => {
            request_document_title(next_id, pending, ws_sink).await;
        }
        _ => {}
    }

    true
}

async fn request_document_title<S>(next_id: &mut u64, pending: &mut HashMap<u64, PendingReply>, ws_sink: &mut S)
where
    S: SinkExt<WsMessage> + Unpin,
{
    let id = alloc_id(next_id);
    pending.insert(id, PendingReply::TitleFetch);
    let payload = json!({
        "id": id,
        "method": "Runtime.evaluate",
        "params": {
            "expression": "document.title",
            "returnByValue": true,
        }
    });
    if send_json(ws_sink, &payload).await.is_err() {
        pending.remove(&id);
    }
}

const fn alloc_id(next_id: &mut u64) -> u64 {
    let current = *next_id;
    *next_id = next_id.saturating_add(1);
    current
}

async fn send_json<S>(ws_sink: &mut S, payload: &Value) -> Result<(), ()>
where
    S: SinkExt<WsMessage> + Unpin,
{
    let text = serde_json::to_string(payload).map_err(|_| ())?;
    ws_sink.send(WsMessage::Text(text.into())).await.map_err(|_| ())
}

fn build_mouse_params(
    event: &str,
    x: f64,
    y: f64,
    button: Option<&str>,
    click_count: Option<u32>,
    delta_x: Option<f64>,
    delta_y: Option<f64>,
) -> Option<Value> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let cdp_type = match event {
        "down" | "mousedown" | "mousePressed" => "mousePressed",
        "up" | "mouseup" | "mouseReleased" => "mouseReleased",
        "move" | "mousemove" | "mouseMoved" => "mouseMoved",
        "wheel" | "mouseWheel" => "mouseWheel",
        _ => return None,
    };
    let default_button = if matches!(cdp_type, "mousePressed" | "mouseReleased") {
        "left"
    } else {
        "none"
    };
    let resolved_button = match button.unwrap_or(default_button) {
        b @ ("left" | "middle" | "right" | "back" | "forward" | "none") => b,
        _ => default_button,
    };
    let resolved_clicks = click_count.unwrap_or(if matches!(cdp_type, "mousePressed" | "mouseReleased") {
        1
    } else {
        0
    });
    let mut obj = serde_json::Map::new();
    obj.insert("type".to_owned(), Value::String(cdp_type.to_owned()));
    obj.insert("x".to_owned(), json!(x));
    obj.insert("y".to_owned(), json!(y));
    obj.insert("button".to_owned(), Value::String(resolved_button.to_owned()));
    obj.insert("clickCount".to_owned(), json!(resolved_clicks));
    if cdp_type == "mouseWheel" {
        let dx = delta_x.filter(|v| v.is_finite()).unwrap_or(0.0);
        let dy = delta_y.filter(|v| v.is_finite()).unwrap_or(0.0);
        obj.insert("deltaX".to_owned(), json!(dx));
        obj.insert("deltaY".to_owned(), json!(dy));
    }
    Some(Value::Object(obj))
}

fn build_key_params(
    event: &str,
    key: &str,
    code: Option<&str>,
    text: Option<&str>,
    modifiers: Option<u32>,
) -> Option<Value> {
    let resolved_text = text.filter(|t| !t.is_empty()).or_else(|| {
        let has_cmd_or_ctrl = modifiers.unwrap_or(0) & (2 | 4) != 0;
        if !has_cmd_or_ctrl && key.chars().count() == 1 {
            Some(key)
        } else {
            None
        }
    });
    let cdp_type = match event {
        "down" | "keydown" | "keyDown" => {
            if resolved_text.is_some() {
                "keyDown"
            } else {
                "rawKeyDown"
            }
        }
        "rawKeyDown" => "rawKeyDown",
        "up" | "keyup" | "keyUp" => "keyUp",
        "char" | "keypress" => "char",
        _ => return None,
    };
    let mut obj = serde_json::Map::new();
    obj.insert("type".to_owned(), Value::String(cdp_type.to_owned()));
    obj.insert("key".to_owned(), Value::String(key.to_owned()));
    if let Some(code_val) = code.filter(|c| !c.is_empty()) {
        obj.insert("code".to_owned(), Value::String(code_val.to_owned()));
    }
    if matches!(cdp_type, "keyDown" | "char") {
        if let Some(txt) = resolved_text {
            obj.insert("text".to_owned(), Value::String(txt.to_owned()));
            obj.insert("unmodifiedText".to_owned(), Value::String(txt.to_owned()));
        }
    }
    if let Some(mods) = modifiers {
        obj.insert("modifiers".to_owned(), json!(mods));
    }
    Some(Value::Object(obj))
}
