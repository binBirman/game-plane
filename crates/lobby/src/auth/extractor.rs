use std::sync::Arc;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;

use crate::http::error::ApiError;

#[derive(Clone)]
pub struct CurrentUser {
    pub uid: i64,
    pub token: String,
    #[allow(dead_code)]
    pub username: String,
    #[allow(dead_code)]
    pub nickname: String,
}

#[axum::async_trait]
impl FromRequestParts<Arc<crate::state::AppState>> for CurrentUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<crate::state::AppState>,
    ) -> Result<Self, Self::Rejection> {
        let header = parts
            .headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .ok_or(ApiError::InvalidCredentials)?;

        let token = header
            .strip_prefix("Bearer ")
            .ok_or(ApiError::InvalidCredentials)?
            .trim();

        let row: Option<(i64, String, String)> = sqlx::query_as(
            "SELECT u.id, u.username, u.nickname
             FROM sessions s JOIN users u ON u.id = s.user_id
             WHERE s.token = ? AND u.id NOT IN (SELECT uid FROM bans) AND datetime(s.expires_at) > datetime('now')",
        )
        .bind(token)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| ApiError::Internal(anyhow::Error::from(e)))?;

        let (uid, username, nickname) = row.ok_or(ApiError::InvalidCredentials)?;

        Ok(CurrentUser { token: token.to_owned(), uid, username, nickname })
    }
}