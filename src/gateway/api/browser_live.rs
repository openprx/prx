//! Authenticated Gateway REST and WebSocket endpoints for persistent browser
//! live-view streaming and one-click human takeover.

use super::{AppState, extract_resource_auth_token};
use crate::browser_live::{
    BrowserControlState, BrowserLiveError, BrowserLiveHub, BrowserWsClientCommand, BrowserWsServerEvent,
    CreateBrowserSessionRequest, NavigateBrowserRequest, SaveSkillRequest,
};
use axum::{
    Json,
    extract::{
        Path, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::broadcast::error::RecvError;

const TAKEOVER_REQUIRED_NOTICE: &str = "Click Take Over to control the browser";

type ApiError = (StatusCode, Json<Value>);

fn map_browser_error(err: BrowserLiveError) -> ApiError {
    let status = match &err {
        BrowserLiveError::InvalidInput(_) => StatusCode::BAD_REQUEST,
        BrowserLiveError::NotFound(_) => StatusCode::NOT_FOUND,
        BrowserLiveError::Closed(_) | BrowserLiveError::Conflict(_) => StatusCode::CONFLICT,
        BrowserLiveError::LaunchFailed(_) | BrowserLiveError::StorageFailed(_) => StatusCode::INTERNAL_SERVER_ERROR,
        BrowserLiveError::CdpFailed(_) => StatusCode::BAD_GATEWAY,
    };
    (status, Json(json!({ "error": err.to_string() })))
}

/// `GET /api/browser/sessions`
pub async fn list_sessions(State(state): State<AppState>) -> Json<Value> {
    let sessions = state.browser_live.list_sessions();
    Json(json!({ "sessions": sessions }))
}

/// `POST /api/browser/sessions`
pub async fn create_session(
    State(state): State<AppState>,
    body: Option<Json<CreateBrowserSessionRequest>>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let req = body.map(|Json(payload)| payload).unwrap_or_default();
    let session = state
        .browser_live
        .create_session(req)
        .await
        .map_err(map_browser_error)?;
    Ok((StatusCode::CREATED, Json(json!({ "session": session }))))
}

/// `GET /api/browser/sessions/{id}`
pub async fn get_session(State(state): State<AppState>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    let session = state.browser_live.get_session(&id).map_err(map_browser_error)?;
    Ok(Json(json!({ "session": session })))
}

/// `POST /api/browser/sessions/{id}/takeover`
pub async fn takeover_session(State(state): State<AppState>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    let session = state.browser_live.take_control(&id).map_err(map_browser_error)?;
    Ok(Json(json!({ "session": session })))
}

/// `POST /api/browser/sessions/{id}/release`
pub async fn release_session(State(state): State<AppState>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    let session = state.browser_live.release_control(&id).map_err(map_browser_error)?;
    Ok(Json(json!({ "session": session })))
}

/// `POST /api/browser/sessions/{id}/navigate`
pub async fn navigate_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<NavigateBrowserRequest>,
) -> Result<Json<Value>, ApiError> {
    let session = state.browser_live.navigate(&id, req).await.map_err(map_browser_error)?;
    Ok(Json(json!({ "session": session })))
}

/// `DELETE /api/browser/sessions/{id}`
pub async fn delete_session(State(state): State<AppState>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    state.browser_live.close_session(&id).await.map_err(map_browser_error)?;
    Ok(Json(json!({ "deleted": true })))
}

/// `GET /api/browser/sessions/{id}/record`
pub async fn get_recording(State(state): State<AppState>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    let recording = state.browser_live.get_recording(&id).map_err(map_browser_error)?;
    Ok(Json(json!({ "recording": recording })))
}

/// `POST /api/browser/sessions/{id}/record/start`
pub async fn start_recording(State(state): State<AppState>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    let (session, recording) = state.browser_live.start_recording(&id).map_err(map_browser_error)?;
    Ok(Json(json!({ "session": session, "recording": recording })))
}

/// `POST /api/browser/sessions/{id}/record/stop`
pub async fn stop_recording(State(state): State<AppState>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    let (session, recording) = state.browser_live.stop_recording(&id).map_err(map_browser_error)?;
    Ok(Json(json!({ "session": session, "recording": recording })))
}

/// `DELETE /api/browser/sessions/{id}/record`
pub async fn clear_recording(State(state): State<AppState>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    let recording = state.browser_live.clear_recording(&id).map_err(map_browser_error)?;
    Ok(Json(json!({ "recording": recording })))
}

/// `POST /api/browser/sessions/{id}/record/save`
pub async fn save_recording(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<SaveSkillRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let saved = state
        .browser_live
        .save_recording_as_skill(&id, req)
        .await
        .map_err(map_browser_error)?;
    let payload = serde_json::to_value(&saved)
        .map_err(|err| map_browser_error(BrowserLiveError::StorageFailed(err.to_string())))?;
    Ok((StatusCode::CREATED, Json(payload)))
}

/// `GET /api/browser/sessions/{id}/ws`
///
/// Authenticated via `Authorization: Bearer` or same-origin `prx_console_token`
/// cookie only (never query-string tokens).
pub async fn ws_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let provided_token = extract_resource_auth_token(&headers);
    if state.pairing.require_pairing() && !state.pairing.is_authenticated(&provided_token) {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "Unauthorized" }))).into_response();
    }

    match state.browser_live.get_session(&id) {
        Ok(summary) if summary.state == BrowserControlState::Closed => {
            return map_browser_error(BrowserLiveError::Closed(id)).into_response();
        }
        Ok(_) => {}
        Err(err) => return map_browser_error(err).into_response(),
    }

    let hub = Arc::clone(&state.browser_live);
    ws.on_upgrade(move |socket| stream_browser_session(socket, hub, id))
}

async fn stream_browser_session(mut socket: WebSocket, hub: Arc<BrowserLiveHub>, session_id: String) {
    let mut sub = match hub.subscribe(&session_id).await {
        Ok(sub) => sub,
        Err(err) => {
            let _ = send_ws_event(
                &mut socket,
                &BrowserWsServerEvent::Error {
                    message: err.to_string(),
                },
            )
            .await;
            return;
        }
    };

    if send_ws_event(
        &mut socket,
        &BrowserWsServerEvent::State {
            session: sub.initial_summary.clone(),
        },
    )
    .await
    .is_err()
    {
        sub.detach().await;
        return;
    }

    loop {
        tokio::select! {
            recv_result = sub.receiver.recv() => {
                match recv_result {
                    Ok(event) => {
                        let closed = matches!(
                            &event,
                            BrowserWsServerEvent::State { session } if session.state == BrowserControlState::Closed
                        );
                        if send_ws_event(&mut socket, &event).await.is_err() || closed {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => break,
                }
            }
            inbound = socket.recv() => {
                match inbound {
                    Some(Ok(Message::Text(text))) => {
                        match serde_json::from_str::<BrowserWsClientCommand>(text.as_ref()) {
                            Ok(cmd) => match hub.send_input(&session_id, cmd).await {
                                Ok(true) => {}
                                Ok(false) => {
                                    if send_ws_event(
                                        &mut socket,
                                        &BrowserWsServerEvent::Notice {
                                            message: TAKEOVER_REQUIRED_NOTICE.to_owned(),
                                        },
                                    )
                                    .await
                                    .is_err()
                                    {
                                        break;
                                    }
                                }
                                Err(err) => {
                                    if send_ws_event(
                                        &mut socket,
                                        &BrowserWsServerEvent::Error {
                                            message: err.to_string(),
                                        },
                                    )
                                    .await
                                    .is_err()
                                    {
                                        break;
                                    }
                                }
                            },
                            Err(err) => {
                                if send_ws_event(
                                    &mut socket,
                                    &BrowserWsServerEvent::Error {
                                        message: format!("invalid browser command: {err}"),
                                    },
                                )
                                .await
                                .is_err()
                                {
                                    break;
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                    Some(Ok(_)) => {}
                }
            }
        }
    }

    sub.detach().await;
}

async fn send_ws_event(socket: &mut WebSocket, event: &BrowserWsServerEvent) -> Result<(), ()> {
    let payload = serde_json::to_string(event).map_err(|_| ())?;
    socket.send(Message::Text(payload.into())).await.map_err(|_| ())
}
