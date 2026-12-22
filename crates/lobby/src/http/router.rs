use axum::routing::{get, post};
use axum::Router;

use super::captcha;
use super::room;
use super::static_files;
use super::user;
use crate::state::SharedState;
use crate::ws_proxy::handler::ws_handler;

pub fn build(state: SharedState) -> Router {
    Router::new()
        .merge(crate::admin::routes(state.clone()))
        .route("/api/register", post(user::register))
        .route("/api/login", post(user::login))
        .route("/api/logout", post(user::logout))
        .route("/api/captcha/challenge", post(captcha::issue))
        .route("/api/friends/:uid", get(super::friends::search))
        .route("/api/friends", get(super::friends::list).post(super::friends::change))
        .route("/api/games", get(room::games))
        .route("/api/rooms", get(room::list).post(room::create))
        .route("/api/rooms/:room_id", get(room::get))
        .route("/api/rooms/:room_id/bots", post(room::bot))
        .route("/api/rooms/:room_id/join", post(room::join))
        .route("/api/rooms/:room_id/leave", post(room::leave))
        .route("/api/rooms/:room_id/start", post(room::start))
        .route("/api/instances/:instance_id/ticket", post(room::ticket))
        .route("/ws/:instance_id", get(ws_handler))
        .fallback(static_files::fallback)
        .with_state(state)
}