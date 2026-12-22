use super::error::ApiError;
use crate::{auth::extractor::CurrentUser, state::SharedState};
use axum::{extract::State, Json};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub struct Action {
    action: String,
    uid: i64,
    room_id: Option<i64>,
}

pub async fn search(
    State(s): State<SharedState>,
    me: CurrentUser,
    axum::extract::Path(uid): axum::extract::Path<i64>,
) -> Result<Json<Value>, ApiError> {
    let nickname: Option<String> =
        sqlx::query_scalar("SELECT nickname FROM users WHERE id=? AND id<>? AND id>0")
            .bind(uid)
            .bind(me.uid)
            .fetch_optional(&s.db)
            .await?;
    Ok(Json(
        nickname
            .map(|nickname| json!({"uid":uid,"nickname":nickname}))
            .unwrap_or(Value::Null),
    ))
}

pub async fn change(
    State(s): State<SharedState>,
    me: CurrentUser,
    Json(a): Json<Action>,
) -> Result<Json<Value>, ApiError> {
    let invalid = || ApiError::InvalidParams("操作已失效，请刷新好友列表".into());
    if a.uid == me.uid || a.uid <= 0 {
        return Err(invalid());
    }
    // The actor is always ?1. Only the recipient can accept or decline.
    let sql = match a.action.as_str() {
        "request" if a.room_id.is_none() => "INSERT OR IGNORE INTO friendships(sender,recipient)
            SELECT ?1,id FROM users WHERE id=?2",
        "request" => "INSERT OR IGNORE INTO friendships(sender,recipient)
            SELECT ?1,?2 FROM room_players a JOIN room_players b USING(room_id) JOIN rooms USING(room_id)
            WHERE a.uid=?1 AND b.uid=?2 AND room_id=?3 AND status<>'Destroyed'",
        "accept" => "UPDATE friendships SET accepted=1 WHERE sender=?2 AND recipient=?1 AND accepted=0",
        "decline" => "DELETE FROM friendships WHERE sender=?2 AND recipient=?1 AND accepted=0",
        "cancel" => "DELETE FROM friendships WHERE sender=?1 AND recipient=?2 AND accepted=0",
        "remove" => "DELETE FROM friendships WHERE accepted=1 AND
            ((sender=?1 AND recipient=?2) OR (sender=?2 AND recipient=?1))",
        "invite" => "INSERT INTO invitations(room_id,sender,recipient,expires)
            SELECT ?3,?1,?2,unixepoch()+120 FROM open_rooms WHERE room_id=?3 AND host_uid=?1
            AND EXISTS(SELECT 1 FROM friends WHERE uid=?1 AND peer=?2)
            AND NOT EXISTS(SELECT 1 FROM room_players WHERE room_id=?3 AND uid=?2)
            ON CONFLICT(room_id,recipient) DO UPDATE SET sender=?1,expires=excluded.expires
            WHERE invitations.expires<=unixepoch()",
        "ignore" => "DELETE FROM invitations WHERE sender=?2 AND recipient=?1 AND room_id=?3",
        _ => return Err(invalid()),
    };
    let mut query = sqlx::query(sql).bind(me.uid).bind(a.uid);
    if matches!(a.action.as_str(), "invite" | "ignore")
        || (a.action == "request" && a.room_id.is_some())
    {
        query = query.bind(a.room_id.ok_or_else(invalid)?);
    }
    if query.execute(&s.db).await?.rows_affected() != 1 {
        return Err(invalid());
    }
    Ok(Json(json!({"ok":true})))
}

pub async fn list(State(s): State<SharedState>, me: CurrentUser) -> Result<Json<Value>, ApiError> {
    sqlx::query("INSERT INTO presence VALUES(?,unixepoch()) ON CONFLICT(uid) DO UPDATE SET seen=excluded.seen")
        .bind(me.uid).execute(&s.db).await?;
    let requests: Vec<(i64, String, bool)> = sqlx::query_as(
        "SELECT u.id,u.nickname,f.recipient=?1 FROM friendships f JOIN users u
         ON u.id=CASE WHEN sender=?1 THEN recipient ELSE sender END
         WHERE (sender=?1 OR recipient=?1) AND accepted=0 ORDER BY u.id",
    )
    .bind(me.uid)
    .fetch_all(&s.db)
    .await?;
    let requests: Vec<_> = requests
        .into_iter()
        .map(|(uid, nickname, incoming)| json!({"uid":uid,"nickname":nickname,"incoming":incoming}))
        .collect();

    // Only expose a room the viewer may see. Prefer an active game over waiting rooms.
    type FriendRow = (i64, String, bool, Option<String>, Option<String>, Option<i64>);
    let rows: Vec<FriendRow> = sqlx::query_as(
        "SELECT u.id,u.nickname,coalesce(pr.seen>unixepoch()-35,0),r.status,p.meta->>'name',o.room_id
         FROM friends f JOIN users u ON u.id=f.peer LEFT JOIN presence pr ON pr.uid=u.id
         LEFT JOIN rooms r ON r.room_id=(
            SELECT x.room_id FROM rooms x JOIN room_players rp USING(room_id)
            WHERE rp.uid=f.peer AND x.status IN ('Waiting','Running','Starting')
            AND (NOT x.friends_only OR x.room_id IN (SELECT room_id FROM room_access WHERE uid=?1))
            ORDER BY x.status='Waiting',x.room_id DESC LIMIT 1)
         LEFT JOIN room_versions v ON v.room_id=r.room_id LEFT JOIN packages p ON p.id=v.game AND p.version=v.version
         LEFT JOIN open_rooms o ON o.room_id=r.room_id AND NOT EXISTS(
            SELECT 1 FROM room_players WHERE room_id=r.room_id AND uid=?1)
         WHERE f.uid=?1 ORDER BY 3 DESC,u.nickname,u.id")
         .bind(me.uid).fetch_all(&s.db).await?;
    let friends: Vec<_> = rows.into_iter().map(|(uid,nickname,online,status,title,room_id)| {
        let status = match (online, status.as_deref()) {
            (false, _) => "offline",
            (_, Some("Waiting")) => "waiting",
            (_, Some(_)) => "playing",
            _ => "idle",
        };
        json!({"uid":uid,"nickname":nickname,"status":status,"title":title.filter(|_|online),"room_id":room_id.filter(|_|online)})
    }).collect();
    let incoming: Vec<(i64, i64, String, String, i64, i64)> = sqlx::query_as(
        "SELECT i.room_id,i.sender,u.nickname,o.title,o.occupied,o.capacity FROM invitations i
         JOIN open_rooms o USING(room_id) JOIN users u ON u.id=i.sender
         WHERE i.recipient=? AND i.expires>unixepoch() ORDER BY i.expires DESC",
    )
    .bind(me.uid)
    .fetch_all(&s.db)
    .await?;
    let invites: Vec<_> = incoming.into_iter().map(|(room_id,uid,nickname,title,count,max)| {
        json!({"room_id":room_id,"uid":uid,"nickname":nickname,"title":title,"count":count,"max":max})
    }).collect();
    let rooms: Vec<(i64, String)> = sqlx::query_as(
        "SELECT room_id,title FROM open_rooms WHERE host_uid=? ORDER BY room_id DESC",
    )
    .bind(me.uid)
    .fetch_all(&s.db)
    .await?;
    let rooms: Vec<_> = rooms
        .into_iter()
        .map(|(room_id, title)| json!({"room_id":room_id,"title":title}))
        .collect();
    Ok(Json(
        json!({"friends":friends,"requests":requests,"invites":invites,"rooms":rooms}),
    ))
}
