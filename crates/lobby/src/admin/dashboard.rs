use super::*;
use std::sync::atomic::Ordering;

async fn rows(db: &SqlitePool, sql: &str) -> Result<Vec<Value>, Error> {
    sqlx::query_scalar::<_, String>(sql)
        .fetch_all(db)
        .await?
        .into_iter()
        .map(|r| serde_json::from_str(&r).map_err(|e| Error::Internal(e.into())))
        .collect()
}

fn metrics() -> Value {
    let load = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok());
    let mem = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let read = |key: &str| {
        mem.lines()
            .find(|s| s.starts_with(key))?
            .split_whitespace()
            .nth(1)?
            .parse::<u64>()
            .ok()
    };
    let memory = read("MemTotal:")
        .zip(read("MemAvailable:"))
        .map(|(t, a)| 100 * t.saturating_sub(a) / t.max(1));
    json!({"load":load,"memory":memory})
}

pub(super) async fn overview(State(s): State<SharedState>) -> Reply {
    let db = &s.db;
    let users=rows(db,"SELECT json_object('id',id,'name',username,'nick',nickname,
        'banned',id IN (SELECT uid FROM bans),'sessions',(SELECT count(*) FROM sessions WHERE user_id=id AND datetime(expires_at)>datetime('now')))
        FROM users ORDER BY id DESC").await?;
    let requests=rows(db,"SELECT json_object('id',request_id,'name',username,'uid',uid,'time',requested,
        'status',CASE WHEN status='issued' AND expires<=unixepoch() THEN 'expired' ELSE status END)
        FROM resets JOIN users ON users.id=uid ORDER BY status='pending' DESC,request_id DESC LIMIT 200").await?;
    let rooms=rows(db,"SELECT json_object('id',room_id,'host',host_uid,'game',game_type,'status',status,
        'members',(SELECT group_concat(u.nickname,'、') FROM room_players p JOIN users u ON u.id=p.uid WHERE p.room_id=r.room_id))
        FROM rooms r WHERE status!='Destroyed' ORDER BY room_id DESC").await?;
    let live = s.instances.monitor().await;
    let mut instances=rows(db,"SELECT json_object('id',instance_id,'room',room_id,'pid',pid,'port',port,'status',status,
        'seconds',unixepoch()-unixepoch(start_time)) FROM game_instances WHERE status IN ('starting','ready','running')").await?;
    for i in &mut instances {
        i["heartbeat"] = json!(live.iter().find(|(id, _, _)| i["id"] == *id).map(|x| x.2));
    }
    let failed=rows(db,"SELECT json_object('id',instance_id,'room',room_id,'time',end_time)
        FROM game_instances WHERE status='abnormal' AND end_time>=datetime('now','-1 day') ORDER BY instance_id DESC").await?;
    let logs=rows(db,"SELECT json_object('at',at,'ip',ip,'action',action,'target',target) FROM admin_log ORDER BY id DESC LIMIT 100").await?;
    let disabled = disabled(db).await?;
    let games:Vec<_>=s.games.list_enabled().iter().map(|g|json!({"game":g.r#type,"name":g.name,"min":g.min_players,"max":g.max_players,"enabled":!disabled.contains(&g.r#type)})).collect();
    Ok(Json(
        json!({"users":users,"requests":requests,"rooms":rooms,"instances":instances,
        "games":games,"logs":logs,"failed":failed,"mode":s.admin.mode,"metrics":metrics(),
        "connections":s.admin.connections.load(Ordering::Relaxed),"version":env!("CARGO_PKG_VERSION")}),
    ))
}

#[derive(Deserialize)]
pub(super) struct Action {
    action: String,
    #[serde(default)]
    id: i64,
    #[serde(default)]
    game: String,
}

pub(super) async fn action(
    State(s): State<SharedState>,
    Extension(a): Extension<Access>,
    Json(p): Json<Action>,
) -> Reply {
    let db = &s.db;
    let id = p.id;
    let mut target = id.to_string();
    let mut data = json!({"ok":true});
    match p.action.as_str() {
        "ban" | "unban" | "kick" => {
            let mut tx = db.begin().await?;
            if !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM users WHERE id=?)")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?
            {
                return Err(invalid());
            }
            if p.action == "unban" {
                sqlx::query("DELETE FROM bans WHERE uid=?")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            } else {
                if p.action == "ban" {
                    sqlx::query("INSERT OR IGNORE INTO bans(uid) VALUES(?)")
                        .bind(id)
                        .execute(&mut *tx)
                        .await?;
                }
                sqlx::query("DELETE FROM sessions WHERE user_id=?")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
            if p.action != "unban" {
                s.instances.revoke(id, None, None).await;
            }
        }
        "approve" | "issue" => {
            data["code"] = json!(accounts::issue(db, id, p.action == "approve").await?)
        }
        "reject" => {
            if sqlx::query(
                "UPDATE resets SET status='rejected' WHERE request_id=? AND status='pending'",
            )
            .bind(id)
            .execute(db)
            .await?
            .rows_affected()
                != 1
            {
                return Err(invalid());
            }
        }
        "enable" | "disable" => {
            if s.games.get(&p.game).is_none() {
                return Err(invalid());
            }
            let sql = if p.action == "disable" {
                "INSERT OR IGNORE INTO disabled_games(game) VALUES(?)"
            } else {
                "DELETE FROM disabled_games WHERE game=?"
            };
            sqlx::query(sql).bind(&p.game).execute(db).await?;
            target = p.game;
        }
        "stop" => {
            if !s.instances.monitor().await.iter().any(|x| x.0 == id) {
                return Err(Error::InstanceNotFound);
            }
            s.instances.stop(id, "admin_stop").await;
        }
        "destroy" => {
            if sqlx::query("UPDATE rooms SET status='Destroyed' WHERE room_id=? AND status IN ('Waiting','Running','Finished')").bind(id).execute(db).await?.rows_affected()!=1{return Err(invalid())}
            for (instance, room, _) in s.instances.monitor().await {
                if room == id {
                    s.instances.stop(instance, "admin_destroy").await;
                }
            }
        }
        _ => return Err(invalid()),
    }
    audit(db, &a, &p.action, &target).await?;
    Ok(Json(data))
}
