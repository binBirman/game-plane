use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use protocol::GameCommand;
use crate::http::error::ApiError;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Child;
use tokio::sync::{mpsc, Mutex};
use tracing::{info, warn};

const READY_TIMEOUT: Duration = Duration::from_secs(10);

/// Parsed shape of a single structured log line emitted by a game binary
/// via `game_sdk::game_log!`. The lobby reads each stderr line from the
/// game subprocess and tries to parse it as this; on success it re-emits
/// the line via `tracing` at the original level/target with the fields
/// inlined into the message. Lines that don't match (e.g. output from
/// `tracing::info!` or any other free-text print) fall through to the
/// plain-text `lobby::game_stderr` target at DEBUG level.
///
/// See `docs/game_log_protocol.md` for the wire format.
#[derive(Debug, Deserialize)]
struct GameLogEntry {
    #[serde(rename = "ts")]
    _ts: String,
    level: String,
    target: String,
    message: String,
    #[serde(default)]
    fields: serde_json::Map<String, serde_json::Value>,
}

/// Forward a single stderr line from a game subprocess through this
/// lobby's structured logging pipeline. Tries to parse as a structured
/// `GameLogEntry` first; falls back to plain-text `lobby::game_stderr`
/// at DEBUG level otherwise.
fn emit_game_log(line: &str, instance_id: i64) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Ok(entry) = serde_json::from_str::<GameLogEntry>(trimmed) {
        // Inline fields as `key=value` so they survive JSON-stringification
        // in the journal (tracing's default JSON formatter preserves Record
        // fields but inlining is portable and grep-friendly).
        let fields_str = entry
            .fields
            .iter()
            .map(|(k, v)| format!("{}={}", k, v))
            .collect::<Vec<_>>()
            .join(" ");
        let full_msg = if fields_str.is_empty() {
            entry.message
        } else {
            format!("{} {}", entry.message, fields_str)
        };
        let span = tracing::info_span!("game_log", instance_id);
        let _enter = span.enter();
        match entry.level.as_str() {
            "error" => tracing::error!(target = %entry.target, "{}", full_msg),
            "warn"  => tracing::warn!(target = %entry.target, "{}", full_msg),
            "info"  => tracing::info!(target = %entry.target, "{}", full_msg),
            "debug" => tracing::debug!(target = %entry.target, "{}", full_msg),
            "trace" => tracing::trace!(target = %entry.target, "{}", full_msg),
            // Unknown level — be conservative and emit at DEBUG so a
            // typo never becomes a noisy journal line.
            _ => tracing::debug!(target = %entry.target, "{}", full_msg),
        }
    } else {
        tracing::debug!(target: "lobby::game_stderr", instance_id, "{}", line);
    }
}
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Starting,
    Ready,
    Running,
    Finished,
    Abnormal,
    Stopped,
}

impl Status {
    #[allow(dead_code)]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Ready => "ready",
            Self::Running => "running",
            Self::Finished => "finished",
            Self::Abnormal => "abnormal",
            Self::Stopped => "stopped",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "event")]
pub enum GameEvent {
    #[serde(rename = "ready")]
    Ready { port: Option<u16> },
    #[serde(rename = "running")]
    Running,
    #[serde(rename = "finished")]
    Finished { #[serde(default)] result: serde_json::Value },
    #[serde(rename = "shutdown")]
    Shutdown,
    #[serde(rename = "heartbeat")]
    Heartbeat { #[serde(default)] occupied: bool },
    /// A player took a game action (predict / play / posterior). Lobby bumps
    /// `game_instances.last_action_at` so the stale-room cleanup can tell a
    /// live game apart from an abandoned one.
    #[serde(rename = "action")]
    Action,
}

fn binding(id: i64, token: &str) -> String {
    format!("{:x}", Sha256::digest(format!("{id}:{token}")))
}

struct ActiveInstance {
    members: Vec<i64>,
    room_id: i64,
    port: u16,
    status: Status,
    last_heartbeat: Instant,
    last_occupied: Option<Instant>,
    stdin_tx: mpsc::Sender<String>,
    child: Arc<Mutex<Option<Child>>>,
}

pub struct InstanceManager {
    grants: Mutex<()>,
    db: SqlitePool,
    #[allow(dead_code)]
    default_bin: PathBuf,
    instances: Arc<Mutex<HashMap<i64, ActiveInstance>>>,
}

impl InstanceManager {
    pub fn new(db: SqlitePool, default_bin: PathBuf) -> Self {
        Self {
            db,
            grants: Mutex::new(()),
            default_bin,
            instances: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn spawn(
        self: &Arc<Self>,
        room_id: i64,
        game_type: &str,
        bin: &std::path::Path,
        init_config: Option<serde_json::Value>,
        players: Vec<protocol::PlayerInit>,
    ) -> Result<i64> {
        let port = allocate_port().await?;

        let init_payload = serde_json::json!({
            "room_id": room_id,
            "game_type": game_type,
            "listen": format!("127.0.0.1:{}", port),
            "players": players,
            "config": init_config,
        });
        let init_line = format!("{}\n", init_payload);

        let mut child = crate::admin::packages::command(bin)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("spawn {}", bin.display()))?;

        let pid = child.id();
        let mut stdin = child.stdin.take().ok_or_else(|| anyhow!("no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| anyhow!("no stdout"))?;
        let stderr = child.stderr.take().ok_or_else(|| anyhow!("no stderr"))?;

        stdin.write_all(init_line.as_bytes()).await?;
        stdin.flush().await?;

        let row: (i64,) = sqlx::query_as(
            "INSERT INTO game_instances (room_id, pid, port, status, start_time) VALUES (?, ?, ?, 'starting', datetime('now')) RETURNING instance_id"
        )
        .bind(room_id)
        .bind(pid.map(|p| p as i64))
        .bind(port as i64)
        .fetch_one(&self.db)
        .await
        .map_err(|e| anyhow!("db insert instance: {e}"))?;
        let instance_id = row.0;

        let (stdin_tx, mut stdin_rx) = mpsc::channel::<String>(16);
        tokio::spawn(async move {
            while let Some(line) = stdin_rx.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
                if stdin.write_all(b"\n").await.is_err() {
                    break;
                }
                if stdin.flush().await.is_err() {
                    break;
                }
            }
        });

        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                emit_game_log(&line, instance_id);
            }
        });

        let child_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(Some(child)));

        let participants = serde_json::to_string(&players.iter().filter(|p|!p.bot).map(|p|p.uid).collect::<Vec<_>>())?;
        let db = self.db.clone();
        let instances = self.instances.clone();
        let child_for_reader = child_slot.clone();
        let stdin_tx_for_reader = stdin_tx.clone();
        // Register before reading ready, even for a process that starts immediately.
        let child_for_store = child_slot.clone();
        self.instances.lock().await.insert(instance_id, ActiveInstance {
            members: players.iter().filter(|p|!p.bot).map(|p| p.uid).collect(),
            room_id,
            port,
            status: Status::Starting,
            last_heartbeat: Instant::now(),
            last_occupied: None,
            stdin_tx,
            child: child_for_store,
        });

        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                let evt: serde_json::Result<GameEvent> = serde_json::from_str(&line);
                let mut g = instances.lock().await;
                match evt {
                    Ok(GameEvent::Ready { port: ready_port }) => {
                        info!(instance_id, ?ready_port, "game ready");
                        if let Some(h) = g.get_mut(&instance_id) {
                            h.status = Status::Ready;
                        }
                        let _ = sqlx::query("UPDATE game_instances SET status='ready' WHERE instance_id=?")
                            .bind(instance_id).execute(&db).await;
                        let _ = sqlx::query("UPDATE rooms SET status='Running' WHERE room_id=?")
                            .bind(h_room_id(&g, instance_id)).execute(&db).await;
                        // Notify game it can formally start the match.
                        let _ = stdin_tx_for_reader
                            .send(serde_json::to_string(&GameCommand::Start).unwrap())
                            .await;
                    }
                    Ok(GameEvent::Running) => {
                        info!(instance_id, "game running");
                        if let Some(h) = g.get_mut(&instance_id) {
                            h.status = Status::Running;
                        }
                        let _ = sqlx::query("UPDATE game_instances SET status='running' WHERE instance_id=?")
                            .bind(instance_id).execute(&db).await;
                    }
                    Ok(GameEvent::Finished { result }) => {
                        info!(instance_id, "game finished");
                        if let Err(e)=sqlx::query("INSERT OR IGNORE INTO match_history(instance,room,game,title,version,members,summary)
                            SELECT ?,rv.room_id,rv.game,json_extract(p.meta,'$.name'),rv.version,?,?
                            FROM room_versions rv JOIN packages p ON p.id=rv.game AND p.version=rv.version WHERE rv.room_id=?")
                            .bind(instance_id).bind(&participants).bind(result["summary"].to_string()).bind(room_id).execute(&db).await {
                            tracing::error!(%e,"history insert failed");
                        }
                        let room_id = h_room_id(&g, instance_id);
                        if let Some(h) = g.get_mut(&instance_id) {
                            h.status = Status::Finished;
                        }
                        let _ = sqlx::query("UPDATE game_instances SET status='finished', end_time=datetime('now') WHERE instance_id=?")
                            .bind(instance_id).execute(&db).await;
                        let _ = sqlx::query("UPDATE rooms SET status='Finished' WHERE room_id=? AND status!='Destroyed' ")
                            .bind(room_id).execute(&db).await;
                        // Drop players whose WS was still down when the game ended
                        // (their room membership expires automatically).
                        if let Some(online) = result.get("online").and_then(|v| v.as_array()) {
                            let online_uids: Vec<i64> = online.iter().filter_map(|v| v.as_i64()).collect();
                            let members: Vec<i64> = sqlx::query_scalar(
                                "SELECT uid FROM room_players WHERE room_id=?",
                            )
                            .bind(room_id)
                            .fetch_all(&db)
                            .await
                            .unwrap_or_default();
                            for uid in members {
                                if !online_uids.contains(&uid) {
                                    let _ = sqlx::query(
                                        "DELETE FROM room_players WHERE room_id=? AND uid=?",
                                    )
                                    .bind(room_id)
                                    .bind(uid)
                                    .execute(&db)
                                    .await;
                                    tracing::info!(room_id, uid, "player auto-removed (offline at game end)");
                                }
                            }
                        }
                        // A virtual seat cannot own a room or keep an empty one alive.
                        if let Err(e)=sqlx::query("UPDATE rooms SET
                            status=CASE WHEN EXISTS(SELECT 1 FROM room_players WHERE room_id=?1) THEN 'Finished' ELSE 'Destroyed' END,
                            host_uid=COALESCE((SELECT uid FROM room_players WHERE room_id=?1 ORDER BY seat LIMIT 1),host_uid)
                            WHERE room_id=?1 AND status='Finished' AND NOT EXISTS(
                                SELECT 1 FROM room_players WHERE room_id=?1 AND uid=rooms.host_uid)")
                            .bind(room_id).execute(&db).await {
                            tracing::error!(%e,"failed to update room owner at game end");
                        }
                        // Reap child + drop instance record.
                        drop(g);
                        if let Some(mut c) = child_for_reader.lock().await.take() {
                            let _ = c.start_kill();
                            let _ = c.wait().await;
                        }
                        instances.lock().await.remove(&instance_id);
                        return;
                    }
                    Ok(GameEvent::Shutdown) => {
                        info!(instance_id, "game shutdown");
                        if let Some(h) = g.get_mut(&instance_id) {
                            h.status = Status::Stopped;
                        }
                    }
                    Ok(GameEvent::Heartbeat { occupied }) => {
                        if let Some(h) = g.get_mut(&instance_id) {
                            h.last_heartbeat = Instant::now();
                            if occupied { h.last_occupied = Some(h.last_heartbeat); }
                        }
                    }
                    Ok(GameEvent::Action) => {
                        // A player acted — keep the instance alive for cleanup.
                        let _ = sqlx::query(
                            "UPDATE game_instances SET last_action_at = datetime('now') WHERE instance_id=?",
                        )
                        .bind(instance_id)
                        .execute(&db)
                        .await;
                    }
                    Err(e) => {
                        warn!(instance_id, error=%e, line=%line, "bad event line");
                    }
                }
                drop(g);
            }
            // stdout closed
            let mut g = instances.lock().await;
            if let Some(h) = g.get_mut(&instance_id) {
                if !matches!(h.status, Status::Stopped | Status::Finished | Status::Abnormal) {
                    h.status = Status::Abnormal;
                    let room = h.room_id;
                    let _ = sqlx::query("UPDATE game_instances SET status='abnormal', end_time=datetime('now') WHERE instance_id=?")
                        .bind(instance_id).execute(&db).await;
                    let _ = sqlx::query("UPDATE rooms SET status='Waiting' WHERE room_id=?")
                        .bind(room).execute(&db).await;
                }
            }
        });

        // Spawn timeout watchdog for this instance (10s to reach ready).
        let instances_wd = self.instances.clone();
        let db_wd = self.db.clone();
        let child_wd = child_slot.clone();
        let stdin_tx_wd = self.instances.clone(); // unused below; ref only
        let _ = stdin_tx_wd;
        tokio::spawn(async move {
            let start = Instant::now();
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let mut g = instances_wd.lock().await;
                let Some(h) = g.get_mut(&instance_id) else { return; };
                if matches!(h.status, Status::Ready | Status::Running | Status::Finished | Status::Stopped | Status::Abnormal) {
                    return;
                }
                if start.elapsed() > READY_TIMEOUT {
                    warn!(instance_id, "ready timeout, killing");
                    h.status = Status::Abnormal;
                    let room = h.room_id;
                    let _ = sqlx::query("UPDATE game_instances SET status='abnormal', end_time=datetime('now') WHERE instance_id=?")
                        .bind(instance_id).execute(&db_wd).await;
                    let _ = sqlx::query("UPDATE rooms SET status='Waiting' WHERE room_id=?")
                        .bind(room).execute(&db_wd).await;
                    drop(g);
                    if let Some(mut c) = child_wd.lock().await.take() {
                        let _ = c.start_kill();
                        let _ = c.wait().await;
                    }
                    instances_wd.lock().await.remove(&instance_id);
                    return;
                }
                drop(g);
            }
        });

        Ok(instance_id)
    }

    pub async fn recently_occupied(&self, id: i64, seconds: u64) -> bool {
        self.instances.lock().await.get(&id).and_then(|h| h.last_occupied)
            .is_some_and(|at| at.elapsed().as_secs() <= seconds.max(6))
    }

    pub async fn monitor(&self) -> Vec<(i64,i64,u64)> {
        self.instances.lock().await.iter().filter(|(_,h)| matches!(h.status, Status::Ready | Status::Starting | Status::Running))
            .map(|(&id,h)| (id,h.room_id,h.last_heartbeat.elapsed().as_secs())).collect()
    }

    pub async fn lookup(&self, instance_id: i64) -> Option<(u16, Status)> {
        let g = self.instances.lock().await;
        g.get(&instance_id).map(|h| (h.port, h.status))
    }

    /// Gracefully stop one instance: send cmd:stop, wait up to SHUTDOWN_GRACE, then kill.
    pub async fn stop(&self, instance_id: i64, reason: &str) {
        let mut g = self.instances.lock().await;
        let Some(h) = g.get_mut(&instance_id) else { return; };
        let line = serde_json::to_string(&GameCommand::Stop { reason: reason.into() }).unwrap();
        let _ = h.stdin_tx.send(line).await;
        let child = h.child.clone();
        let room_id = h.room_id;
        h.status = Status::Stopped;
        drop(g);

        let deadline = Instant::now() + SHUTDOWN_GRACE;
        loop {
            let mut g = self.instances.lock().await;
            if !g.contains_key(&instance_id) {
                return;
            }
            // A shutdown event marks the instance stopped but leaves it in the map.
            let mut slot = child.lock().await;
            let exited = match slot.as_mut() {
                Some(c) => matches!(c.try_wait(), Ok(Some(_))),
                None => true,
            };
            if exited || Instant::now() >= deadline {
                if let Some(mut c) = slot.take().filter(|_| !exited) {
                    warn!(instance_id, "graceful shutdown timeout, force-killing");
                    let _ = c.start_kill();
                    let _ = c.wait().await;
                }
                drop(slot);
                g.remove(&instance_id);
                let _ = sqlx::query("UPDATE game_instances SET status='stopped', end_time=datetime('now') WHERE instance_id=?")
                    .bind(instance_id).execute(&self.db).await;
                let status = if reason == "admin_stop" { "Waiting" } else { "Destroyed" };
                let _ = sqlx::query("UPDATE rooms SET status=? WHERE room_id=? AND status != 'Destroyed'")
                    .bind(status).bind(room_id).execute(&self.db).await;
                return;
            }
            drop(slot);
            drop(g);
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    #[allow(dead_code)]
    pub async fn send_start(&self, instance_id: i64) {
        let g = self.instances.lock().await;
        if let Some(h) = g.get(&instance_id) {
            let line = serde_json::to_string(&GameCommand::Start).unwrap();
            let _ = h.stdin_tx.send(line).await;
        }
    }

    /// Mark abnormal any instance without heartbeat for >15s.
    pub async fn check_timeouts(&self) -> Vec<i64> {
        let mut timed_out = Vec::new();
        let mut g = self.instances.lock().await;
        for (id, h) in g.iter_mut() {
            if matches!(h.status, Status::Stopped | Status::Finished | Status::Abnormal) {
                continue;
            }
            if h.last_heartbeat.elapsed() > Duration::from_secs(15) {
                warn!(instance_id = id, "heartbeat timeout");
                h.status = Status::Abnormal;
                let room = h.room_id;
                let _ = sqlx::query("UPDATE game_instances SET status='abnormal', end_time=datetime('now') WHERE instance_id=?")
                    .bind(id).execute(&self.db).await;
                let _ = sqlx::query("UPDATE rooms SET status='Waiting' WHERE room_id=?")
                    .bind(room).execute(&self.db).await;
                timed_out.push(*id);
            }
        }
        timed_out
    }

    pub async fn issue_ticket(&self, id: i64, uid: i64, token: &str)
        -> Result<serde_json::Value, ApiError>
    {
        // Order grant and revoke without holding the instance map across SQL or I/O.
        let _order = self.grants.lock().await;
        let (room, tx) = {
            let map = self.instances.lock().await;
            let h = map.get(&id).ok_or(ApiError::InstanceNotFound)?;
            if !matches!(h.status, Status::Ready | Status::Running) {
                return Err(ApiError::InstanceNotReady);
            }
            if !h.members.contains(&uid) { return Err(ApiError::NotInRoom); }
            (h.room_id, h.stdin_tx.clone())
        };
        let session_until: i64 = sqlx::query_scalar(
            "SELECT unixepoch(s.expires_at) FROM sessions s
             JOIN room_players rp ON rp.uid=s.user_id
             WHERE rp.room_id=? AND s.user_id=? AND s.token=?
             AND unixepoch(s.expires_at)>unixepoch('now')"
        ).bind(room).bind(uid).bind(token).fetch_optional(&self.db).await
            .map_err(|e| ApiError::Internal(e.into()))?.ok_or(ApiError::InvalidCredentials)?;
        let ticket = crate::auth::session::generate_token();
        let expires_at = session_until.min(chrono::Utc::now().timestamp() + 30);
        let cmd = GameCommand::Grant {
            uid, ticket: ticket.clone(), expires_at, session_until, binding: binding(id, token),
        };
        tx.try_send(serde_json::to_string(&cmd).unwrap()).map_err(|_| ApiError::InstanceNotReady)?;
        Ok(serde_json::json!({"ticket": ticket, "expires_at": expires_at}))
    }

    // Call after deleting the session. The shared guard orders in-flight ticket requests.
    pub async fn revoke(&self, uid: i64, token: Option<&str>, room: Option<i64>) {
        let _order = self.grants.lock().await;
        let targets: Vec<_> = self.instances.lock().await.iter()
            .filter(|(_, h)| h.members.contains(&uid) && (room.is_none() || room == Some(h.room_id)))
            .map(|(&id, h)| (id, h.stdin_tx.clone(), h.child.clone())).collect();
        for (id, tx, child) in targets {
            let cmd = GameCommand::Revoke { uid, binding: token.map(|t| binding(id, t)) };
            let send = tx.send(serde_json::to_string(&cmd).unwrap());
            if !matches!(tokio::time::timeout(Duration::from_secs(1), send).await, Ok(Ok(()))) {
                warn!(instance_id = id, "cannot deliver revocation, stopping child");
                if let Some(c) = child.lock().await.as_mut() { let _ = c.start_kill(); }
            }
        }
    }

    /// Iterate active instances; stop everything (called on SIGTERM).
    pub async fn shutdown_all(&self) {
        let ids: Vec<i64> = self.instances.lock().await.keys().copied().collect();
        for id in ids {
            self.stop(id, "lobby_shutdown").await;
        }
    }
}

fn h_room_id(map: &HashMap<i64, ActiveInstance>, instance_id: i64) -> i64 {
    map.get(&instance_id).map(|h| h.room_id).unwrap_or(0)
}

async fn allocate_port() -> Result<u16> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}
