//! Authenticated read-only OS permissions and GUI session posture endpoint.

use axum::{Json, http::StatusCode};

pub async fn get_system_permissions()
-> Result<Json<crate::platform::permissions::OsPermissionsReport>, (StatusCode, Json<serde_json::Value>)> {
    tokio::task::spawn_blocking(crate::platform::permissions::collect_os_permissions_report)
        .await
        .map(Json)
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("failed to collect OS permissions report: {error}")
                })),
            )
        })
}
