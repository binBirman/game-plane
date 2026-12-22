//! Game SDK: 通信骨架（无游戏逻辑）。
//!
//! 各游戏 crate 通过实现 [`GameLogic`] trait 并调用 [`run`] 启动。
//! SDK 负责：stdin init 解析、WS 服务、游戏票据校验、心跳、lifecycle 事件、
//! 按 viewer 的 `snapshot()` 推送给各玩家。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use protocol::LobbyInit;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, Mutex};
use tracing::{info, warn};

pub mod log;
pub use log::Level;

/// Initialize tracing for a game binary. Output goes to stderr so stdout
/// stays clean for the JSON line protocol that Lobby reads.
pub fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
}

/// Emit a structured log line to stderr in the [game-log protocol] format
/// (one JSON object per line). `target` is automatically set to the calling
/// module's path. `init_tracing()` is NOT required.
///
/// # Examples
///
/// ```ignore
/// use game_sdk::game_log;
///
/// game_log!(info, "apply_posterior accepted", uid = 42, rank_count = 5);
/// game_log!(warn, "out of time", uid = 42, phase = "play");
/// game_log!(debug, "snapshot built", players = 5);
/// ```
///
/// The macro emits a JSON line like:
/// `{"ts":"2026-08-17T06:18:01.123456Z","level":"info","target":"foo::bar",
/// "message":"apply_posterior accepted","fields":{"uid":42,"rank_count":5}}`
///
/// [game-log protocol]: ../../docs/game_log_protocol.md
#[macro_export]
macro_rules! game_log {
    ($level:ident, $msg:expr $(, $field:ident = $value:expr)* $(,)?) => {{
        // The macro receives the level as a lowercase identifier (e.g.
        // `info`, `debug`) which matches `tracing::Level` and the wire
        // format. The in-process `Level` enum uses CamelCase variants, so
        // map at expansion time. An unknown level falls back to `Info`
        // rather than a hard error so a typo never crashes the game.
        let level = match ::std::stringify!($level) {
            "trace" => $crate::Level::Trace,
            "debug" => $crate::Level::Debug,
            "info" => $crate::Level::Info,
            "warn" => $crate::Level::Warn,
            "error" => $crate::Level::Error,
            _ => $crate::Level::Info,
        };
        let target = ::std::module_path!();
        let msg: &str = $msg;
        let mut fields = ::serde_json::Map::new();
        $(
            fields.insert(
                ::std::stringify!($field).to_string(),
                ::serde_json::json!($value),
            );
        )*
        $crate::log::emit(level, target, msg, &fields);
    }};
}

/// 当前阶段信息（推送给客户端，供 UI 展示）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhaseInfo {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_player: Option<i64>,
    #[serde(default)]
    pub awaiting: Vec<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_limit_ms: Option<u64>,
}

/// 单次 action 的处理结果。
#[derive(Debug)]
pub enum ActionOutcome {
    Ok,
    Reject(String),
    GameOver,
}

/// 游戏逻辑 trait。每个游戏 crate 实现一次。
#[async_trait]
pub trait GameLogic: Send + Sync + 'static {
    type Config: Default
        + Serialize
        + for<'de> Deserialize<'de>
        + Clone
        + Send
        + Sync;

    /// 用玩家列表与配置构造。
    fn new(players: &[protocol::PlayerInit], config: &Self::Config) -> Self;

    /// 给指定玩家的快照视图。`None` = 全公开（旁观者 / 结算）。
    fn snapshot(&self, viewer: Option<i64>) -> Value;

    /// 处理一个 action；返回 [`ActionOutcome`]。
    fn handle_action(&mut self, uid: i64, action: Value) -> ActionOutcome;

    /// 游戏是否结束。
    fn is_over(&self) -> bool;

    /// 当前阶段。
    fn phase(&self) -> PhaseInfo;


    /// 游戏结束时的全局结果（写 DB / UI 展示）。
    fn result(&self) -> Value {
        Value::Null
    }

    /// 玩家数下限（Lobby `start` 前校验）。
    fn min_players(&self) -> usize {
        2
    }

    /// 玩家数上限。
    fn max_players(&self) -> usize {
        8
    }

    /// 显示名（注册表 / UI）。
    fn game_name(&self) -> &'static str {
        "Game"
    }

    /// Called roughly every second while the game is running. Games with a
    /// step timer (timeout → auto-skip / auto-play) implement this to check
    /// deadlines and apply proxy actions. Default: no-op.
    fn tick(&mut self) {
        // default no-op
    }

    /// Called whenever a player successfully authenticates (login or
    /// reconnect). Games that want to delay starting until all players are
    /// present implement this (e.g. track who has joined and only kick off
    /// the first round once everyone is in). Default: no-op.
    fn on_player_login(&mut self, _uid: i64) {
        // default no-op
    }
}

/// 启动游戏：读 stdin init → 解析 config → bind WS → 发 ready → 跑事件循环。
///
/// 调用方需要在 main 中先初始化 tracing。`init.config` 若有则作为 `L::Config` 解析，缺省用 `L::Config::default()`。
pub async fn run<L: GameLogic>(init: LobbyInit) -> anyhow::Result<()> {
    let config: L::Config = match init.config.as_ref() {
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| anyhow::anyhow!("parse game config: {e}"))?,
        None => L::Config::default(),
    };

    info!(
        room_id = init.room_id,
        players = init.players.len(),
        "game-sdk starting"
    );

    let logic = Arc::new(Mutex::new(L::new(&init.players, &config)));
    let registry: ConnRegistry = Arc::new(Mutex::new(HashMap::new()));
    let sessions = Arc::new(Mutex::new(Tickets::default()));
    let members: Vec<_> = init.players.iter().map(|p| p.uid).collect();

    let app = Router::new()
        .route("/ws", get(ws_handler::<L>))
        .with_state((logic.clone(), registry.clone(), sessions.clone()));
    let listener = tokio::net::TcpListener::bind(&init.listen).await?;
    let port = listener.local_addr()?.port();
    info!(port, "ws listening");

    println!("{{\"event\":\"ready\",\"port\":{port}}}");

    // Heartbeat task
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        loop {
            tick.tick().await;
            println!("{{\"event\":\"heartbeat\"}}");
        }
    });

    // Game-logic tick: lets games enforce step timeouts (auto-skip / auto-play)
    // even when no player sends an action. Runs every second.
    {
        let logic = logic.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            loop {
                tick.tick().await;
                let mut g = logic.lock().await;
                g.tick();
            }
        });
    }

    // Stdin cmd reader
    use protocol::GameCommand;
    tokio::spawn(async move {
        let stdin = tokio::io::stdin();
        let mut reader = BufReader::new(stdin).lines();
        while let Ok(Some(line)) = reader.next_line().await {
            if let Ok(evt) = serde_json::from_str::<GameCommand>(&line) {
                match evt {
                    GameCommand::Start => println!("{{\"event\":\"running\"}}"),
                    GameCommand::Stop { reason } => {
                        println!("{{\"event\":\"shutdown\"}}");
                        info!(reason, "stopping");
                        std::process::exit(0);
                    }
                    GameCommand::Grant { uid, ticket, expires_at, session_until, binding } => {
                        if members.contains(&uid) {
                            sessions.lock().await.add(ticket, Grant { uid, expires_at, session_until, binding });
                        }
                    }
                    GameCommand::Revoke { uid, binding } => {
                        let mut tickets = sessions.lock().await;
                        tickets.revoke(uid, binding.as_deref());
                        let mut live = registry.lock().await;
                        if live.get(&uid).is_some_and(|c| binding.as_ref().map_or(true, |key| key == &c.binding)) {
                            live.remove(&uid);
                        }
                    }
                }
            }
        }
        // No control pipe means no further revocations can be received.
        std::process::exit(0);
    });

    axum::serve(listener, app).await?;
    Ok(())
}

// ─── internal ─────────────────────────────────────────────────────────

struct Grant {
    uid: i64,
    expires_at: i64,
    session_until: i64,
    binding: String,
}

#[derive(Default)]
struct Tickets(HashMap<String, Grant>);

impl Tickets {
    fn add(&mut self, key: String, grant: Grant) {
        let now = chrono::Utc::now().timestamp();
        self.0.retain(|_, g| g.expires_at > now);
        self.0.insert(key, grant);
    }

    fn take(&mut self, uid: i64, key: &str) -> Option<Grant> {
        let now = chrono::Utc::now().timestamp();
        let grant = self.0.get(key)?;
        if grant.uid != uid || grant.expires_at <= now || grant.session_until <= now {
            return None;
        }
        self.0.remove(key)
    }

    fn revoke(&mut self, uid: i64, binding: Option<&str>) {
        self.0.retain(|_, g| g.uid != uid || binding.is_some_and(|key| g.binding != key));
    }
}

#[cfg(test)]
mod ticket_tests {
    use super::*;

    #[test]
    fn ticket_expiry_and_session_expiry_are_independent() {
        let now = chrono::Utc::now().timestamp();
        let mut tickets = Tickets::default();
        for (expiry, session) in [(now, now + 60), (now + 30, now)] {
            tickets.add("key".into(), Grant {
                uid: 7, binding: "a".into(), expires_at: expiry, session_until: session,
            });
            assert!(tickets.take(7, "key").is_none());
        }
    }

    #[test]
    fn revoke_only_matching_device_then_entire_player() {
        let mut tickets = Tickets::default();
        let until = chrono::Utc::now().timestamp() + 30;
        for (uid, key) in [(7, "a"), (7, "b"), (8, "c")] {
            tickets.add(key.into(), Grant {
                uid, binding: key.into(), expires_at: until, session_until: until,
            });
        }
        tickets.revoke(7, Some("a"));
        assert!(tickets.take(7, "a").is_none());
        assert!(tickets.0.contains_key("b"));
        tickets.revoke(7, None);
        assert!(tickets.take(7, "b").is_none());
        assert!(tickets.take(8, "c").is_some());
        assert!(tickets.take(8, "c").is_none());
    }
}

struct Connection {
    binding: String,
    tx: mpsc::Sender<ServerMsg>,
    // Dropping this sender cancels the old socket on reconnect or logout.
    _cancel: tokio::sync::oneshot::Sender<()>,
}

type ConnRegistry = Arc<Mutex<HashMap<i64, Connection>>>;

#[derive(Debug, Serialize)]
#[serde(tag = "type")]
enum ServerMsg {
    #[serde(rename = "login_ok")]
    LoginOk,
    #[serde(rename = "snapshot")]
    Snapshot { state: Value },
    #[serde(rename = "pong")]
    Pong,
    #[serde(rename = "game")]
    #[allow(dead_code)]
    Game { data: Value },
    #[serde(rename = "game_error")]
    GameError { code: String, message: String },
    #[serde(rename = "error")]
    Error { code: String, message: String },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
enum ClientMsg {
    #[serde(rename = "login")]
    Login { uid: i64, ticket: String },
    #[serde(rename = "reconnect")]
    Reconnect { uid: i64, ticket: String },
    #[serde(rename = "ping")]
    Ping,
    #[serde(rename = "game")]
    Game { data: Value },
}

async fn ws_handler<L: GameLogic>(
    ws: WebSocketUpgrade,
    axum::extract::State((logic, registry, sessions)): axum::extract::State<(
        Arc<Mutex<L>>,
        ConnRegistry,
        Arc<Mutex<Tickets>>,
    )>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket::<L>(socket, logic, registry, sessions))
}

async fn handle_socket<L: GameLogic>(
    socket: WebSocket,
    logic: Arc<Mutex<L>>,
    registry: ConnRegistry,
    sessions: Arc<Mutex<Tickets>>,
) {
    let (mut sender, mut receiver) = socket.split();

    let Some(Ok(Message::Text(text))) = receiver.next().await else { return };
    let (uid, ticket) = match serde_json::from_str::<ClientMsg>(&text) {
        Ok(ClientMsg::Login { uid, ticket } | ClientMsg::Reconnect { uid, ticket }) => (uid, ticket),
        _ => {
            let _ = send_err(&mut sender, "BAD_FRAME", "expected login or reconnect").await;
            return;
        }
    };
    let (tx, mut rx) = mpsc::channel::<ServerMsg>(16);
    let (cancel, mut revoked) = tokio::sync::oneshot::channel();
    // The WS frame can arrive slightly before the corresponding stdin grant.
    let mut tickets = sessions.lock().await;
    for _ in 0..20 {
        if tickets.0.contains_key(&ticket) { break; }
        drop(tickets);
        tokio::time::sleep(Duration::from_millis(10)).await;
        tickets = sessions.lock().await;
    }
    let Some(grant) = tickets.take(uid, &ticket) else {
        drop(tickets);
        let _ = send_err(&mut sender, "INVALID_SESSION", "invalid game ticket").await;
        return;
    };
    registry.lock().await.insert(uid, Connection {
        binding: grant.binding, tx: tx.clone(), _cancel: cancel,
    });
    drop(tickets);
    logic.lock().await.on_player_login(uid);
    let lifetime = (grant.session_until - chrono::Utc::now().timestamp()).max(0) as u64;
    let expiry = tokio::time::sleep(Duration::from_secs(lifetime));
    tokio::pin!(expiry);

    if send_msg(&mut sender, &ServerMsg::LoginOk).await.is_err() {
        cleanup(&registry, uid, &tx).await;
        return;
    }

    // Initial snapshot (per-viewer), with `online` set from the registry.
    let initial = logic.lock().await.snapshot(Some(uid));
    let online: Vec<i64> = registry.lock().await.keys().copied().collect();
    let initial = inject_online(initial, online);
    if send_msg(&mut sender, &ServerMsg::Snapshot { state: initial })
        .await
        .is_err()
    {
        cleanup(&registry, uid, &tx).await;
        return;
    }

    // Outbound pump: forward queued ServerMsg to WS
    let mut sender_for_outbound = sender; // rename for clarity
    let outbound = tokio::spawn(async move {
        while let Some(m) = rx.recv().await {
            if send_msg(&mut sender_for_outbound, &m).await.is_err() {
                break;
            }
        }
    });

    // Inbound loop
    let game_over = false;
    loop {
        let msg = tokio::select! {
            biased;
            _ = &mut revoked => break,
            _ = &mut expiry => break,
            frame = receiver.next() => match frame {
                Some(Ok(msg)) => msg,
                _ => break,
            },
        };
        match msg {
            Message::Text(t) => match serde_json::from_str::<ClientMsg>(&t) {
                Ok(ClientMsg::Ping) => {
                    let _ = tx.send(ServerMsg::Pong).await;
                }
                Ok(ClientMsg::Game { data }) => {
                    let outcome = {
                        let mut g = logic.lock().await;
                        if !matches!(revoked.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty))
                            || chrono::Utc::now().timestamp() >= grant.session_until { break; }
                        g.handle_action(uid, data)
                    };
                    match outcome {
                        ActionOutcome::Ok => {
                            println!("{{\"event\":\"action\"}}"); // lobby bumps last_action_at
                            broadcast_snapshot(&logic, &registry).await;
                        }
                        ActionOutcome::Reject(reason) => {
                            let _ = tx
                                .send(ServerMsg::GameError {
                                    code: "INVALID_MOVE".into(),
                                    message: reason,
                                })
                                .await;
                        }
                        ActionOutcome::GameOver => {
                            let _ = game_over; // suppress unused_assignments (loop exits via `break`)
                            println!("{{\"event\":\"action\"}}"); // even final move keeps it alive
                            println_online_finished(&registry).await;
                            broadcast_snapshot(&logic, &registry).await;
                            break;
                        }
                    }
                    // Check game-over signal from logic itself
                    let over = logic.lock().await.is_over();
                    if over {
                        let _ = game_over;
                        println_online_finished(&registry).await;
                        broadcast_snapshot(&logic, &registry).await;
                        break;
                    }
                }
                Ok(ClientMsg::Login { .. } | ClientMsg::Reconnect { .. }) => {
                    let _ = tx
                        .send(ServerMsg::Error {
                            code: "ALREADY_LOGGED_IN".into(),
                            message: "session already established".into(),
                        })
                        .await;
                }
                Err(e) => {
                    warn!(error=%e, "bad frame");
                }
            },
            Message::Close(_) => break,
            _ => {}
        }
    }

    // Inbound loop ended. Drop the channel's sender halves so the outbound
    // pump's `rx.recv()` returns `None` and it drains naturally. Aborting
    // the pump here would race with `broadcast_snapshot` — the last
    // game-over snapshot is queued via `tx.send()` and can be lost if the
    // pump is killed before flushing it onto the wire.
    cleanup(&registry, uid, &tx).await;
    drop(tx);
    let _ = outbound.await;
}

async fn cleanup(registry: &ConnRegistry, uid: i64, tx: &mpsc::Sender<ServerMsg>) {
    let mut r = registry.lock().await;
    if r.get(&uid).is_some_and(|c| c.tx.same_channel(tx)) {
        r.remove(&uid);
    }
}

/// Emit `{"event":"finished","result":{"online":[...]}}` so the lobby can drop
/// players whose WS is still down when the game ends.
async fn println_online_finished(registry: &ConnRegistry) {
    let online: Vec<i64> = registry.lock().await.keys().copied().collect();
    let result = serde_json::json!({ "online": online });
    println!("{{\"event\":\"finished\",\"result\":{result}}}");
}

async fn broadcast_snapshot<L: GameLogic>(
    logic: &Arc<Mutex<L>>,
    registry: &ConnRegistry,
) {
    // Build per-player snapshots under game lock, then send under registry lock (drop game lock first).
    let pending: Vec<(i64, Value)> = {
        let g = logic.lock().await;
        let r = registry.lock().await;
        let online: Vec<i64> = r.keys().copied().collect();
        r.keys()
            .map(|uid| (*uid, inject_online(g.snapshot(Some(*uid)), online.clone())))
            .collect()
    };
    for (uid, snap) in pending {
        let target = registry.lock().await.get(&uid).map(|c| c.tx.clone());
        if let Some(tx) = target {
            let _ = tx.send(ServerMsg::Snapshot { state: snap }).await;
        }
    }
}

/// Add the `online` (list of uids with a live WS) to a snapshot object.
/// Snapshot is a JSON object; we insert `online` if the key isn't already set.
fn inject_online(mut snap: Value, online: Vec<i64>) -> Value {
    if let Value::Object(ref mut m) = snap {
        if !m.contains_key("online") {
            m.insert("online".to_string(), serde_json::to_value(online).unwrap_or(Value::Array(vec![])));
        }
    }
    snap
}

async fn send_msg(
    sender: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    msg: &ServerMsg,
) -> Result<(), axum::Error> {
    let text = serde_json::to_string(msg)
        .map_err(axum::Error::new)?;
    sender
        .send(Message::Text(text))
        .await
        .map_err(axum::Error::new)
}

async fn send_err(
    sender: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    code: &str,
    msg: &str,
) -> Result<(), axum::Error> {
    send_msg(
        sender,
        &ServerMsg::Error {
            code: code.into(),
            message: msg.into(),
        },
    )
    .await
}