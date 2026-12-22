use super::*;
use crate::games::{
    registry::{public_view, GameEntry},
    GameRegistry,
};
use axum::extract::Path;
use base64::{engine::general_purpose::STANDARD, Engine};
use std::path::PathBuf;

macro_rules! bundled {
    ($id:literal) => {{
        macro_rules! file {
            ($path:literal) => {
                include_str!(concat!("../../../games/", $id, "/package/", $path))
            };
        }
        let mut m: Value = serde_json::from_str(file!("manifest.json"))?;
        m["rules"] = json!(file!("rules.md"));
        m["cover"] = json!(format!(
            "data:image/png;base64,{}",
            STANDARD.encode(include_bytes!(concat!(
                "../../../games/",
                $id,
                "/package/cover.png"
            )))
        ));
        let html = file!("client/index.html")
            .replace("/*STYLE*/", include_str!("../../static/style.css"))
            .replace(
                "/*CARDS*/",
                if $id == "tictactoe" {
                    ""
                } else {
                    include_str!("../../static/card-render.js")
                },
            )
            .replace("/*GAME*/", file!("client/game.js"));
        (m, html)
    }};
}

pub(crate) async fn seed(db: &SqlitePool, reg: &GameRegistry) -> anyhow::Result<()> {
    for g in reg.list_enabled() {
        let (mut m, html) = match g.r#type.as_str() {
            "tictactoe" => bundled!("tictactoe"),
            "take_your_position" => bundled!("take_your_position"),
            _ => (public_view(g), String::new()),
        };
        m["icon"] = json!(match g.r#type.as_str() {
            "tictactoe" => "tic-tac-toe",
            "take_your_position" => "cards",
            _ => "generic",
        });
        m["type"] = json!(g.r#type);
        m["id"] = json!(g.r#type);
        m["variants"] = json!(g.variants);
        m["min_players"] = json!(g.min_players);
        m["max_players"] = json!(g.max_players);
        if m["version"].is_null() {
            m["version"] = json!("0.0.0")
        }
        let v = m["version"].as_str().unwrap();
        sqlx::query("INSERT INTO packages(id,version,meta,binary,client,builtin,active,tested)
            VALUES(?,?,?,?,?,1,NOT EXISTS(SELECT 1 FROM packages WHERE id=?),1)
            ON CONFLICT(id,version) DO UPDATE SET binary=excluded.binary,client=excluded.client WHERE packages.builtin=1")
            .bind(&g.r#type).bind(v).bind(m.to_string()).bind(g.binary.to_string_lossy().as_ref()).bind(html).bind(&g.r#type).execute(db).await?;
    }
    sqlx::query("INSERT OR IGNORE INTO room_versions SELECT r.room_id,p.id,p.version FROM rooms r JOIN packages p ON p.id=r.game_type AND p.active=1").execute(db).await?;
    Ok(())
}

pub(crate) async fn catalog(db: &SqlitePool, admin: bool) -> Result<Vec<Value>, Error> {
    let rows:Vec<(String,bool,bool,bool,bool)>=sqlx::query_as("SELECT meta,active,builtin,tested,id NOT IN(SELECT game FROM disabled_games) FROM packages WHERE deleted=0 AND (active=1 OR ?) ORDER BY id,version DESC").bind(admin).fetch_all(db).await?;
    let mut games = vec![];
    for (raw, active, builtin, tested, enabled) in rows {
        if !admin && !enabled {
            continue;
        }
        let mut m: Value = serde_json::from_str(&raw).map_err(|_| invalid())?;
        if admin {
            m["active"] = json!(active);
            m["builtin"] = json!(builtin);
            m["tested"] = json!(tested);
            m["enabled"] = json!(enabled);
        }
        games.push(m)
    }
    Ok(games)
}

pub(crate) async fn lookup(
    db: &SqlitePool,
    id: &str,
    room: Option<i64>,
) -> Result<(GameEntry, Value), Error> {
    let (meta,bin):(String,String)=sqlx::query_as("SELECT meta,binary FROM packages WHERE id=? AND deleted=0 AND
        CASE WHEN ? IS NULL THEN active=1 ELSE version=(SELECT version FROM room_versions WHERE room_id=?) END")
        .bind(id).bind(room).bind(room).fetch_optional(db).await?.ok_or_else(||Error::GameTypeUnsupported(id.into()))?;
    let m: Value = serde_json::from_str(&meta).map_err(|_| invalid())?;
    let mut entry = m.clone();
    entry["binary"] = json!(bin);
    Ok((serde_json::from_value(entry).map_err(|_| invalid())?, m))
}
pub(super) async fn room_package(
    State(s): State<SharedState>,
    Path(id): Path<i64>,
    u: CurrentUser,
) -> Reply {
    let (raw,html):(String,String)=sqlx::query_as("SELECT p.meta,CASE WHEN EXISTS(SELECT 1 FROM room_players WHERE room_id=? AND uid=?) THEN client ELSE '' END FROM packages p JOIN room_versions r ON p.id=r.game AND p.version=r.version JOIN rooms rm USING(room_id) WHERE room_id=? AND deleted=0
        AND (NOT rm.friends_only OR room_id IN (SELECT room_id FROM room_access WHERE uid=?))")
        .bind(id).bind(u.uid).bind(id).bind(u.uid).fetch_optional(&s.db).await?.ok_or(Error::RoomNotFound)?;
    Ok(Json(
        json!({"game":serde_json::from_str::<Value>(&raw).map_err(|_|invalid())?,"html":html}),
    ))
}
pub(crate) fn settings(meta: &Value, config: Option<Value>) -> Result<Value, Error> {
    let mut out = json!({});
    let mut input = config.unwrap_or(json!({}));
    let map = input.as_object_mut().ok_or_else(invalid)?;
    for field in meta["settings"].as_array().into_iter().flatten() {
        let k = field["key"].as_str().ok_or_else(invalid)?;
        let v = map.remove(k).unwrap_or_else(|| field["default"].clone());
        let valid = match field["type"].as_str() {
            Some("select" | "radio") => field["options"].as_array().is_some_and(|a| a.contains(&v)),
            Some("switch") => v.is_boolean(),
            Some("number") => v.as_i64().is_some_and(|n| {
                n >= field["min"].as_i64().unwrap_or(i64::MIN)
                    && n <= field["max"].as_i64().unwrap_or(i64::MAX)
            }),
            _ => false,
        };
        if !valid {
            return Err(Error::InvalidParams(format!("设置项无效: {k}")));
        }
        out[k] = v;
    }
    if !map.is_empty() {
        return Err(invalid());
    }
    Ok(out)
}

use std::process::Stdio;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};
const ROOT: &str = "/var/lib/gameplane-games";
pub(crate) fn command(bin: &std::path::Path) -> Command {
    if bin.starts_with(ROOT) || std::env::var("GAMEPLANE_ISOLATE").as_deref() == Ok("1") {
        let mut c = Command::new("/usr/bin/sudo");
        c.args(["-n", "/usr/local/bin/gameplane-run"])
            .arg(bin)
            .env_clear();
        c
    } else {
        Command::new(bin)
    }
}

fn problem(msg: impl Into<String>) -> Error {
    Error::InvalidParams(msg.into())
}
fn internal(e: impl std::fmt::Display) -> Error {
    tracing::error!(%e,"package operation failed");
    problem("游戏包操作失败，请检查运行环境和服务日志")
}
async fn test(bin: &std::path::Path, m: &Value) -> Result<(), Error> {
    let count = m["min_players"].as_u64().ok_or_else(invalid)?;
    let players: Vec<Value> = (1..=count).map(|uid| json!({"uid":uid})).collect();
    let init = json!({"room_id":0,"game_type":m["id"],"listen":"127.0.0.1:0","players":players,"config":settings(m,None)?});
    let mut child = command(bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(internal)?;
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    input
        .write_all(format!("{init}\n").as_bytes())
        .await
        .map_err(internal)?;
    let mut ready = false;
    loop {
        let line = lines
            .next_line()
            .await
            .map_err(internal)?
            .ok_or_else(|| problem("进程提前退出，请检查架构及隔离服务"))?;
        let event: Value = serde_json::from_str(&line).map_err(|_| problem("协议输出不是 JSON"))?;
        match event["event"].as_str() {
            Some("ready") if event["port"].as_u64().is_some_and(|x| x > 0 && x <= 65535) => {
                ready = true;
                input
                    .write_all(b"{\"cmd\":\"start\"}\n")
                    .await
                    .map_err(internal)?;
            }
            Some("heartbeat") if ready => break,
            _ => {}
        }
    }
    input
        .write_all(b"{\"cmd\":\"stop\",\"reason\":\"check\"}\n")
        .await
        .map_err(internal)?;
    drop(input);
    if !child.wait().await.map_err(internal)?.success() {
        return Err(problem("进程未正常退出"));
    }
    Ok(())
}

async fn import(db: &SqlitePool, p: &Value) -> Result<String, Error> {
    if !cfg!(target_os = "linux") || !std::path::Path::new("/usr/local/bin/gameplane-run").is_file()
    {
        return Err(problem("请先在 Linux 安装 Game Plane 隔离运行环境"));
    }
    let bytes = STANDARD
        .decode(p["archive"].as_str().ok_or_else(invalid)?)
        .map_err(|_| invalid())?;
    if bytes.len() > 24 * 1024 * 1024 {
        return Err(problem("压缩包不得超过 24 MiB"));
    }
    let path = PathBuf::from(ROOT).join(format!("{:032x}", rand::random::<u128>()));
    let zip = path.with_extension("zip");
    let mut f = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&zip)
        .await
        .map_err(internal)?;
    f.write_all(&bytes).await.map_err(internal)?;
    drop(f);
    let output = Command::new("/usr/bin/python3")
        .args([
            "-I",
            "-c",
            include_str!("../../../../tools/game_package.py"),
        ])
        .arg(&zip)
        .arg(&path)
        .kill_on_drop(true)
        .output()
        .await;
    let _ = tokio::fs::remove_file(&zip).await;
    let result=async{
        let out=output.map_err(internal)?;
        if !out.status.success(){return Err(problem(String::from_utf8_lossy(&out.stderr).to_string()))}
        let (meta,client):(Value,String)=serde_json::from_slice(&out.stdout).map_err(internal)?;
        settings(&meta,None)?;
        let id=meta["id"].as_str().ok_or_else(invalid)?;
        let ver=meta["version"].as_str().ok_or_else(invalid)?;
        let r=sqlx::query("INSERT OR IGNORE INTO packages(id,version,meta,binary,client,builtin) VALUES(?,?,?,?,?,0)")
            .bind(id).bind(ver).bind(meta.to_string()).bind(path.to_string_lossy().as_ref()).bind(client).execute(db).await?;
        if r.rows_affected()==0{return Err(problem("该版本已经存在，请递增版本号"))}
        Ok(format!("{id}@{ver}"))
    }.await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&path).await;
    }
    result
}

pub(super) async fn manage(
    State(s): State<SharedState>,
    Extension(a): Extension<Access>,
    Json(p): Json<Value>,
) -> Reply {
    let db = &s.db;
    let action = p["action"].as_str().ok_or_else(invalid)?;
    if !s.admin.package_limit.check(a.ip).await {
        return Err(Error::RateLimited);
    }
    let hash: String = sqlx::query_scalar("SELECT hash FROM admin_account")
        .fetch_one(db)
        .await?;
    if !password::verify_password(p["password"].as_str().ok_or_else(invalid)?, &hash)? {
        audit(db, &a, "package_denied", action).await?;
        return Err(problem("管理员密码错误"));
    }
    if action == "import" {
        let target = import(db, &p).await?;
        audit(db, &a, action, &target).await?;
        return Ok(Json(json!({"target":target})));
    }
    let id = p["id"].as_str().ok_or_else(invalid)?;
    let ver = p["version"].as_str().ok_or_else(invalid)?;
    let (raw, bin, builtin, tested): (String, String, bool, bool) = sqlx::query_as(
        "SELECT meta,binary,builtin,tested FROM packages WHERE id=? AND version=? AND deleted=0",
    )
    .bind(id)
    .bind(ver)
    .fetch_optional(db)
    .await?
    .ok_or_else(invalid)?;
    let mut m: Value = serde_json::from_str(&raw).map_err(internal)?;
    let target = format!("{id}@{ver}");
    match action {
        "edit" => {
            for (key, limit) in [
                ("name", 80),
                ("description", 500),
                ("author", 100),
                ("rules", 65536),
                ("cover", 720000),
            ] {
                if let Some(x) = p[key].as_str() {
                    if x.len() > limit || key == "name" && x.trim().is_empty() {
                        return Err(problem("字段过长或游戏名称为空"));
                    }
                    if key == "cover"
                        && !["png", "jpeg", "webp"]
                            .iter()
                            .any(|fmt| x.starts_with(&format!("data:image/{fmt};base64,")))
                    {
                        return Err(problem("封面格式错误"));
                    }
                    m[key] = json!(x)
                }
            }
            if let Some(n) = p["estimated_minutes"].as_u64() {
                m["estimated_minutes"] = json!(n)
            }
            if let Some(n) = p["order"].as_i64() {
                m["order"] = json!(n)
            }
            let old_settings = m["settings"].clone();
            if p.get("defaults").is_some() && !p["defaults"].is_object() {
                return Err(problem("默认设置必须为 JSON 对象"));
            }
            if let Some(defaults) = p["defaults"].as_object() {
                if let Some(fields) = m["settings"].as_array_mut() {
                    for field in fields {
                        if let Some(v) = defaults.get(field["key"].as_str().unwrap_or("")) {
                            field["default"] = v.clone()
                        }
                    }
                }
                settings(&m, None)?;
            }
            sqlx::query("UPDATE packages SET meta=?,tested=CASE WHEN ? THEN 0 ELSE tested END WHERE id=? AND version=? AND deleted=0")
                .bind(m.to_string()).bind(m["settings"]!=old_settings).bind(id).bind(ver).execute(db).await?;
        }
        "test" => {
            tokio::time::timeout(
                Duration::from_secs(18),
                test(std::path::Path::new(&bin), &m),
            )
            .await
            .map_err(|_| problem("等待 ready、心跳或退出超时"))??;
            sqlx::query("UPDATE packages SET tested=1 WHERE id=? AND version=? AND meta=?")
                .bind(id)
                .bind(ver)
                .bind(&raw)
                .execute(db)
                .await?;
            let html: String =
                sqlx::query_scalar("SELECT client FROM packages WHERE id=? AND version=?")
                    .bind(id)
                    .bind(ver)
                    .fetch_one(db)
                    .await?;
            audit(db, &a, action, &target).await?;
            let key = format!("{:032x}", rand::random::<u128>());
            *s.admin.trial.lock().await = Some(trial::Trial {
                key: key.clone(),
                cookie: a.cookie,
                created: std::time::Instant::now(),
                bin: bin.into(),
                meta: m,
            });
            return Ok(Json(json!({"html":html,"trial":key})));
        }
        "publish" if tested => {
            let mut tx = db.begin().await?;
            sqlx::query("UPDATE packages SET active=0 WHERE id=?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            let r = sqlx::query(
                "UPDATE packages SET active=1 WHERE id=? AND version=? AND tested=1 AND deleted=0",
            )
            .bind(id)
            .bind(ver)
            .execute(&mut *tx)
            .await?;
            if r.rows_affected() != 1 {
                return Err(invalid());
            }
            sqlx::query("DELETE FROM disabled_games WHERE game=?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
        }
        "delete" => {
            let r=sqlx::query("UPDATE packages SET active=0,deleted=1,client='',meta='{}' WHERE id=? AND version=? AND deleted=0 AND NOT EXISTS(
                SELECT 1 FROM room_versions v JOIN rooms r USING(room_id) WHERE v.game=? AND v.version=? AND
                (r.status!='Destroyed' OR EXISTS(SELECT 1 FROM game_instances i WHERE i.room_id=r.room_id AND i.status IN ('starting','ready','running'))))")
                .bind(id).bind(ver).bind(id).bind(ver).execute(db).await?;
            if r.rows_affected() != 1 {
                return Err(problem("请先解散使用该版本的房间并停止实例"));
            }
            if !builtin && std::path::Path::new(&bin).parent() == Some(std::path::Path::new(ROOT)) {
                tokio::fs::remove_file(&bin).await.map_err(internal)?;
            }
        }
        _ => return Err(problem("操作无效或版本尚未测试")),
    }
    audit(db, &a, action, &target).await?;
    Ok(ok())
}
