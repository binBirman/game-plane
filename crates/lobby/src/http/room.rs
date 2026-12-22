use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use serde::{Deserialize, Serialize};
use tracing::Instrument;

use crate::auth::extractor::CurrentUser;
use crate::admin::packages;
use crate::http::error::ApiError;
use crate::state::SharedState;

#[derive(Debug, Deserialize)]
pub struct CreateReq {
    #[serde(default)]
    pub friends_only: bool,
    pub game_type: String,
    #[serde(default)]
    pub variant: Option<String>,
    #[serde(default)]
    pub config: Option<serde_json::Value>,
    /// Per-action refresh + whole-game reserve, or "unlimited".
    #[serde(default)]
    pub timer_preset: Option<String>,
}

fn validate_timer_preset(p: &str) -> bool {
    if p == "unlimited" { return true; }
    let Some((a,b)) = p.split_once('+') else { return false; };
    a.parse::<u32>().is_ok_and(|n| n > 0) && b.parse::<u32>().is_ok()
}

#[derive(Debug, Serialize)]
pub struct PlayerInfo {
    pub uid: i64,
    pub nickname: String,
    pub seat: i32,
    pub bot: bool,
}

#[derive(Debug, Serialize)]
pub struct RoomInfo {
    pub friends_only: bool,
    pub room_id: i64,
    pub game_type: String,
    pub host_uid: i64,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    pub players: Vec<PlayerInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_instance_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_players: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_players: Option<usize>,
    /// Per-action refresh + whole-game reserve, or "unlimited".
    /// `null` for non-TYP games (tictactoe has no time limit).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timer_preset: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct CreateResp {
    pub room_id: i64,
    pub status: String,
}

pub async fn create(
    State(state): State<SharedState>,
    user: CurrentUser,
    Json(req): Json<CreateReq>,
) -> Result<impl IntoResponse, ApiError> {
    let span = tracing::info_span!(
        "room.create",
        game_type = %req.game_type,
        uid = user.uid
    );

    async move {
        crate::admin::check_game(&state.db, &req.game_type).await?;
        let (entry,meta)=packages::lookup(&state.db,&req.game_type,None).await?;
        let config=packages::settings(&meta,req.config.clone())?;

        if let Some(v) = &req.variant {
            if !entry.variants.is_empty() && !entry.variants.iter().any(|x| x == v) {
                return Err(ApiError::InvalidParams(format!(
                    "unknown variant '{}' for game_type '{}'",
                    v, req.game_type
                )));
            }
        }

        let config_str = config.to_string();

        let timer_preset = req.timer_preset.clone().or_else(||config["timer_preset"].as_str().map(str::to_owned)).unwrap_or_else(|| "30+60".to_string());
        if !validate_timer_preset(&timer_preset) {
            return Err(ApiError::InvalidParams(format!(
                "timer_preset must be unlimited or A+B with A > 0 (got '{timer_preset}')"
            )));
        }

        let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await.map_err(|e| ApiError::Internal(e.into()))?;

        if req.friends_only && !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM friends WHERE uid=?)")
            .bind(user.uid).fetch_one(&mut *tx).await? {
            return Err(ApiError::InvalidParams("添加好友后可创建好友房".into()));
        }
        let row: (i64,) = sqlx::query_as(
            "INSERT INTO rooms (game_type, host_uid, status, variant, config, timer_preset, friends_only) VALUES (?, ?, 'Waiting', ?, ?, ?, ?) RETURNING room_id",
        )
        .bind(&req.game_type)
        .bind(user.uid)
        .bind(&req.variant)
        .bind(&config_str)
        .bind(&timer_preset)
        .bind(req.friends_only)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;
        let room_id = row.0;
        let pin=sqlx::query("INSERT INTO room_versions SELECT ?,id,version FROM packages WHERE id=? AND version=? AND active=1 AND deleted=0 AND id NOT IN(SELECT game FROM disabled_games)")
            .bind(room_id).bind(&req.game_type).bind(meta["version"].as_str()).execute(&mut *tx).await?;
        if pin.rows_affected()!=1{return Err(ApiError::GameTypeUnsupported(req.game_type.clone()))}

        sqlx::query("INSERT INTO room_players (room_id, uid, seat) VALUES (?, ?, 0)")
            .bind(room_id)
            .bind(user.uid)
            .execute(&mut *tx)
            .await
            .map_err(|e| ApiError::Internal(e.into()))?;

        tx.commit().await.map_err(|e| ApiError::Internal(e.into()))?;

        tracing::info!(room_id, "room created");
        Ok((
            StatusCode::CREATED,
            Json(CreateResp { room_id, status: "Waiting".into() }),
        ))
    }
    .instrument(span)
    .await
}

pub async fn get(
    State(state): State<SharedState>,
    user: CurrentUser,
    Path(room_id): Path<i64>,
) -> Result<Json<RoomInfo>, ApiError> {
    let span = tracing::info_span!("room.get", room_id);
    let db = state.db.clone();

    async move {
        let row: Option<(String, i64, String, Option<String>, String, bool)> = sqlx::query_as(
            "SELECT game_type, host_uid, status, variant, timer_preset, friends_only FROM rooms
             WHERE room_id = ? AND (NOT friends_only OR room_id IN (SELECT room_id FROM room_access WHERE uid=?))",
        )
        .bind(room_id)
        .bind(user.uid)
        .fetch_optional(&db)
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;

        let (game_type, host_uid, status, variant, timer_preset, friends_only) =
            row.ok_or(ApiError::RoomNotFound)?;
        // Room-page heartbeat: whoever is viewing this room keeps it alive.
        let _ = sqlx::query("UPDATE rooms SET last_active_at = datetime('now') WHERE room_id = ?")
            .bind(room_id)
            .execute(&db)
            .await;
        let entry = packages::lookup(&state.db,&game_type,Some(room_id)).await?.0;
        let timer_preset_opt: Option<String> =
            if game_type == "take_your_position" { Some(timer_preset) } else { None };
        let (min_players, max_players) = (Some(entry.min_players),Some(entry.max_players));

        let players: Vec<(i64, String, i32)> = sqlx::query_as(
            "SELECT uid,nickname,seat FROM occupied_seats WHERE room_id=? ORDER BY seat",
        )
        .bind(room_id)
        .fetch_all(&db)
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;

        // Latest instance id (any active or most-recent finished one).
        let current_instance_id: Option<i64> = sqlx::query_scalar(
            "SELECT instance_id FROM game_instances WHERE room_id = ? \
             ORDER BY instance_id DESC LIMIT 1",
        )
        .bind(room_id)
        .fetch_optional(&db)
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;

        Ok(Json(RoomInfo {
            friends_only,
            room_id,
            game_type,
            host_uid,
            status,
            variant,
            players: players.into_iter().map(|(uid, nickname, seat)| PlayerInfo { uid, nickname, seat, bot:uid<0 }).collect(),
            current_instance_id,
            min_players,
            max_players,
            timer_preset: timer_preset_opt,
        }))
    }
    .instrument(span)
    .await
}

pub async fn join(
    State(state): State<SharedState>,
    user: CurrentUser,
    Path(room_id): Path<i64>,
) -> Result<Json<RoomInfo>, ApiError> {
    let span = tracing::info_span!("room.join", room_id, uid = user.uid);

    async move {
        let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await.map_err(|e| ApiError::Internal(e.into()))?;

        let row: Option<(String, i64, String, Option<String>, String, bool)> = sqlx::query_as(
            "SELECT game_type, host_uid, status, variant, timer_preset, friends_only FROM rooms
             WHERE room_id = ? AND (NOT friends_only OR room_id IN (SELECT room_id FROM room_access WHERE uid=?))",
        )
        .bind(room_id)
        .bind(user.uid)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;
        let (game_type, host_uid, status, variant, timer_preset, friends_only) = row.ok_or(ApiError::RoomNotFound)?;

        if status != "Waiting" {
            return Err(ApiError::RoomNotWaiting);
        }

        let pinned=packages::lookup(&state.db,&game_type,Some(room_id)).await?.0;
        let max_p=pinned.max_players;

        let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM occupied_seats WHERE room_id = ?")
            .bind(room_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| ApiError::Internal(e.into()))?;
        if count.0 as usize >= max_p {
            return Err(ApiError::RoomFull);
        }

        let existing: Option<(i64,)> = sqlx::query_as("SELECT uid FROM room_players WHERE room_id = ? AND uid = ?")
            .bind(room_id)
            .bind(user.uid)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| ApiError::Internal(e.into()))?;
        if existing.is_some() {
            return Err(ApiError::AlreadyInRoom);
        }

        // seat = next free index in [0..max_p)
        let taken: Vec<(i32,)> = sqlx::query_as(
            "SELECT seat FROM occupied_seats WHERE room_id = ? ORDER BY seat",
        )
        .bind(room_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;
        let taken: Vec<i32> = taken.into_iter().map(|(s,)| s).collect();
        let seat = (0..max_p as i32).find(|i| !taken.contains(i)).unwrap_or(0);

        sqlx::query("INSERT INTO room_players (room_id, uid, seat) VALUES (?, ?, ?)")
            .bind(room_id)
            .bind(user.uid)
            .bind(seat)
            .execute(&mut *tx)
            .await
            .map_err(|e| ApiError::Internal(e.into()))?;

        tx.commit().await.map_err(|e| ApiError::Internal(e.into()))?;

        let players: Vec<(i64, String, i32)> = sqlx::query_as(
            "SELECT uid,nickname,seat FROM occupied_seats WHERE room_id=? ORDER BY seat",
        )
        .bind(room_id)
        .fetch_all(&state.db)
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;

        let timer_preset_opt: Option<String> =
            if game_type == "take_your_position" { Some(timer_preset) } else { None };
        Ok(Json(RoomInfo {
            friends_only,
            room_id,
            game_type,
            host_uid,
            status,
            variant,
            players: players.into_iter().map(|(uid, nickname, seat)| PlayerInfo { uid, nickname, seat, bot:uid<0 }).collect(),
            current_instance_id: None,
            min_players: Some(pinned.min_players),
            max_players: Some(max_p),
            timer_preset: timer_preset_opt,
        }))
    }
    .instrument(span)
    .await
}

pub async fn leave(
    State(state): State<SharedState>,
    user: CurrentUser,
    Path(room_id): Path<i64>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let span = tracing::info_span!("room.leave", room_id, uid = user.uid);

    async move {
        let mut tx = state.db.begin_with("BEGIN IMMEDIATE").await?;
        // Pull host_uid up front — we need it to decide whether to promote.
        let host_uid: i64 = sqlx::query_scalar("SELECT host_uid FROM rooms WHERE room_id = ?")
            .bind(room_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| ApiError::Internal(e.into()))?;

        let affected = sqlx::query("DELETE FROM room_players WHERE room_id = ? AND uid = ?")
            .bind(room_id)
            .bind(user.uid)
            .execute(&mut *tx)
            .await
            .map_err(|e| ApiError::Internal(e.into()))?;

        if affected.rows_affected() == 0 {
            return Err(ApiError::NotInRoom);
        }

        state.instances.revoke(user.uid, None, Some(room_id)).await;

        // Auto-close when empty; otherwise, if the host left, promote the
        // earliest-joined remaining player so every room always has a host.
        let remaining: Vec<(i64,)> = sqlx::query_as(
            "SELECT uid FROM room_players WHERE room_id = ? \
             ORDER BY joined_at ASC, seat ASC LIMIT 1",
        )
        .bind(room_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;

        if remaining.is_empty() {
            sqlx::query("UPDATE rooms SET status='Destroyed' WHERE room_id = ?")
                .bind(room_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| ApiError::Internal(e.into()))?;
        } else if host_uid == user.uid {
            let new_host = remaining[0].0;
            sqlx::query("UPDATE rooms SET host_uid = ? WHERE room_id = ?")
                .bind(new_host)
                .bind(room_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| ApiError::Internal(e.into()))?;
            tracing::info!(room_id, old_host = user.uid, new_host, "host promoted");
        }

        tx.commit().await?;
        Ok(Json(serde_json::json!({"ok": true})))
    }
    .instrument(span)
    .await
}

#[derive(Debug, Serialize)]
pub struct StartResp {
    pub instance_id: i64,
    pub ws_url: String,
}

#[derive(sqlx::FromRow)]
struct RoomRowStart {
    game_type: String,
    host_uid: i64,
    status: String,
    config: Option<String>,
    timer_preset: String,
}

pub async fn ticket(
    State(state): State<SharedState>,
    Path(id): Path<i64>,
    user: CurrentUser,
) -> Result<impl IntoResponse, ApiError> {
    let grant = state.instances.issue_ticket(id, user.uid, &user.token).await?;
    Ok(([(axum::http::header::CACHE_CONTROL, "no-store")], Json(grant)))
}

pub async fn start(
    State(state): State<SharedState>,
    user: CurrentUser,
    Path(room_id): Path<i64>,
) -> Result<Json<StartResp>, ApiError> {
    let span = tracing::info_span!("room.start", room_id, uid = user.uid);

    async move {
        let row: Option<RoomRowStart> = sqlx::query_as(
            "SELECT game_type, host_uid, status, config, timer_preset FROM rooms WHERE room_id = ?",
        )
        .bind(room_id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;
        let RoomRowStart { game_type, host_uid, status, config: config_str, timer_preset } =
            row.ok_or(ApiError::RoomNotFound)?;

        if host_uid != user.uid {
            return Err(ApiError::NotHost);
        }

        // Allow start from Waiting or Finished (replay).
        if !matches!(status.as_str(), "Waiting" | "Finished") {
            return Err(ApiError::RoomNotWaiting);
        }

        let (entry,_)=packages::lookup(&state.db,&game_type,Some(room_id)).await?;

        crate::admin::check_game(&state.db, &game_type).await?;
        // Fail fast with a clear 503 instead of letting `Command::spawn` blow
        // up later — most "500" reports trace back to PATH/lobby.env mistakes.
        match entry.resolve_binary() {
            crate::games::registry::BinResolve::Ok => {}
            crate::games::registry::BinResolve::NotFound(why) => {
                tracing::error!(
                    game_type = %game_type,
                    bin = %entry.binary.display(),
                    why = %why,
                    "game binary missing"
                );
                return Err(ApiError::GameBinaryNotFound(format!(
                    "{} ({})",
                    entry.binary.display(),
                    why
                )));
            }
            crate::games::registry::BinResolve::NotExecutable => {
                tracing::error!(
                    game_type = %game_type,
                    bin = %entry.binary.display(),
                    "game binary not executable"
                );
                return Err(ApiError::GameBinaryNotFound(format!(
                    "{} (not executable — chmod +x)",
                    entry.binary.display()
                )));
            }
        }

        let mut tx=state.db.begin_with("BEGIN IMMEDIATE").await?;
        let rows: Vec<_> = sqlx::query_scalar::<_, i64>(
            "SELECT uid FROM occupied_seats WHERE room_id = ? ORDER BY seat",
        )
        .bind(room_id)
        .fetch_all(&mut *tx).await?
        .into_iter().map(|uid| protocol::PlayerInit { uid,bot:uid<0 }).collect();

        if rows.len() < entry.min_players {
            return Err(ApiError::NotEnoughPlayers);
        }
        if rows.len() > entry.max_players {
            return Err(ApiError::RoomFull);
        }

        // Mark Starting
        let claimed = sqlx::query("UPDATE rooms SET status='Starting' WHERE room_id=? AND host_uid=? AND status IN ('Waiting','Finished')")
            .bind(room_id).bind(user.uid)
            .execute(&mut *tx).await?;
        if claimed.rows_affected() != 1 { return Err(ApiError::RoomNotWaiting); }
        tx.commit().await?;

        let mut init_config = config_str
            .as_deref()
            .map(|s| serde_json::from_str(s).unwrap_or(serde_json::Value::Null))
            .unwrap_or_else(|| serde_json::json!({}));
        if !init_config.is_object() { init_config = serde_json::json!({}); }
        // Inject timer preset so the game process knows the per-round/global budget.
        // Stored in config.timer_preset and parsed by the game SDK.
        if game_type=="take_your_position" {
            let m=init_config.as_object_mut().expect("normalized config");
            m.insert("timer_preset".to_string(), serde_json::Value::String(timer_preset.clone()));
        }

        let instance_id = state
            .instances
            .spawn(room_id, &game_type, &entry.binary, Some(init_config), rows.clone())
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "spawn failed");
                // Rollback room status on failure (spec §1.1).
                let db = state.db.clone();
                let rid = room_id;
                tokio::spawn(async move {
                    let _ = sqlx::query("UPDATE rooms SET status='Waiting' WHERE room_id = ?")
                        .bind(rid)
                        .execute(&db)
                        .await;
                });
                ApiError::InstanceStartFailed(format!("{e:#}"))
            })?;

        let ws_url = format!("ws://{}:{}/ws/{}", state.public_host, state.public_port, instance_id);

        tracing::info!(instance_id, ws_url = %ws_url, "game started");
        Ok(Json(StartResp { instance_id, ws_url }))
    }
    .instrument(span)
    .await
}

#[derive(Debug, Serialize)]
pub struct ListResp {
    pub rooms: Vec<RoomInfo>,
}

pub async fn list(
    State(state): State<SharedState>,
    user: CurrentUser,
) -> Result<Json<ListResp>, ApiError> {
    type RoomRow = (i64, String, i64, String, Option<String>, String, bool);
    let rows: Vec<RoomRow> = sqlx::query_as(
        "SELECT room_id, game_type, host_uid, status, variant, timer_preset, friends_only FROM rooms
         WHERE status IN ('Waiting', 'Running') AND (NOT friends_only OR room_id IN (SELECT room_id FROM room_access WHERE uid=?))
         ORDER BY room_id DESC",
    )
    .bind(user.uid)
    .fetch_all(&state.db)
    .await
    .map_err(|e| ApiError::Internal(e.into()))?;

    let mut rooms = Vec::with_capacity(rows.len());
    for (room_id, game_type, host_uid, status, variant, timer_preset, friends_only) in rows {
        let players: Vec<(i64, String, i32)> = sqlx::query_as(
            "SELECT uid,nickname,seat FROM occupied_seats WHERE room_id=? ORDER BY seat",
        )
        .bind(room_id)
        .fetch_all(&state.db)
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;
        let entry = packages::lookup(&state.db,&game_type,Some(room_id)).await?.0;
        let timer_preset_opt: Option<String> =
            if game_type == "take_your_position" { Some(timer_preset) } else { None };
        let (min_players, max_players) = (Some(entry.min_players),Some(entry.max_players));
        rooms.push(RoomInfo {
            friends_only,
            room_id,
            game_type,
            host_uid,
            status,
            variant,
            players: players.into_iter().map(|(uid, nickname, seat)| PlayerInfo { uid, nickname, seat, bot:uid<0 }).collect(),
            current_instance_id: None,
            min_players,
            max_players,
            timer_preset: timer_preset_opt,
        });
    }

    Ok(Json(ListResp { rooms }))
}

#[derive(Debug, Serialize)]
pub struct GamesResp {
    pub games: Vec<serde_json::Value>,
}

pub async fn games(State(state): State<SharedState>) -> Result<Json<GamesResp>, ApiError> {
    let games=packages::catalog(&state.db,false).await?;
    Ok(Json(GamesResp { games }))
}
#[derive(Deserialize)]
pub struct BotRequest { seat:i32, add:bool }
pub async fn bot(State(s):State<SharedState>,Path(id):Path<i64>,user:CurrentUser,Json(p):Json<BotRequest>)->Result<Json<serde_json::Value>,ApiError>{
    let mut tx=s.db.begin_with("BEGIN IMMEDIATE").await?;
    let (host,status,limit,max):(i64,String,i32,i32)=sqlx::query_as(
        "SELECT r.host_uid,r.status,COALESCE(json_extract(p.meta,'$.max_bots'),0),json_extract(p.meta,'$.max_players')
         FROM rooms r JOIN room_versions v USING(room_id) JOIN packages p ON p.id=v.game AND p.version=v.version WHERE r.room_id=?")
        .bind(id).fetch_optional(&mut *tx).await?.ok_or(ApiError::RoomNotFound)?;
    if host!=user.uid{return Err(ApiError::NotHost)}
    if !matches!(status.as_str(),"Waiting"|"Finished"){return Err(ApiError::RoomNotWaiting)}
    let invalid=||ApiError::InvalidParams("机器人席位不可用".into());
    if !(0..max).contains(&p.seat)||limit==0{return Err(invalid())}
    let count=if p.add{
        sqlx::query("INSERT INTO room_bots(room_id,seat) SELECT ?1,?2 WHERE NOT EXISTS(SELECT 1 FROM occupied_seats WHERE room_id=?1 AND seat=?2)
         AND (SELECT count(*) FROM room_bots WHERE room_id=?1)<?3")
         .bind(id).bind(p.seat).bind(limit).execute(&mut *tx).await?
    }else{
        sqlx::query("DELETE FROM room_bots WHERE room_id=? AND seat=?").bind(id).bind(p.seat).execute(&mut *tx).await?
    };
    if count.rows_affected()!=1{return Err(invalid())}
    sqlx::query("UPDATE rooms SET last_active_at=datetime('now') WHERE room_id=?").bind(id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(serde_json::json!({"ok":true})))
}
