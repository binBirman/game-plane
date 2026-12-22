//! Private, short-lived table. The administrator can switch among synthetic seats.
use super::*;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use futures_util::{SinkExt, StreamExt};
use std::{path::PathBuf, process::Stdio, time::Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_tungstenite::{connect_async, tungstenite::Message as Frame};

pub(super) struct Trial {
    pub(super) key: String,
    pub(super) cookie: String,
    pub(super) created: Instant,
    pub(super) bin: PathBuf,
    pub(super) meta: Value,
}

pub(super) async fn open(
    State(s): State<SharedState>,
    Extension(a): Extension<Access>,
    h: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, Error> {
    let scheme = if a.secure { "https" } else { "http" };
    if header(&h, "origin") != format!("{scheme}://{}", header(&h, "host")) {
        return Err(Error::AdminDenied);
    }
    Ok(ws
        .max_message_size(65536)
        .on_upgrade(move |mut socket| async move {
            let Ok(Some(Ok(Message::Text(key)))) =
                tokio::time::timeout(Duration::from_secs(5), socket.recv()).await
            else {
                return;
            };
            let trial = {
                let mut slot = s.admin.trial.lock().await;
                if !slot.as_ref().is_some_and(|t| {
                    t.key == key
                        && t.cookie == a.cookie
                        && t.created.elapsed() < Duration::from_secs(60)
                }) {
                    return;
                }
                slot.take().unwrap()
            };
            if let Ok(Err(e)) =
                tokio::time::timeout(Duration::from_secs(600), run(trial, &mut socket)).await
            {
                tracing::warn!(%e,"private game trial stopped");
            }
        }))
}

async fn run(t: Trial, socket: &mut WebSocket) -> anyhow::Result<()> {
    let n = t.meta["min_players"].as_u64().unwrap();
    let players: Vec<_> = (1..=n).map(|uid| json!({"uid":uid})).collect();
    let port = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await?
        .local_addr()?
        .port();
    let init = json!({"room_id":0,"game_type":t.meta["id"],"listen":format!("127.0.0.1:{port}"),"players":players,"config":packages::settings(&t.meta,None)?});
    let mut proc = packages::command(&t.bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut input = proc.stdin.take().unwrap();
    let mut lines = BufReader::new(proc.stdout.take().unwrap()).lines();
    input.write_all(format!("{init}\n").as_bytes()).await?;
    let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
        .await??
        .unwrap_or_default();
    anyhow::ensure!(
        serde_json::from_str::<Value>(&line)?["event"] == "ready",
        "missing ready"
    );
    input.write_all(b"{\"cmd\":\"start\"}\n").await?;
    let (events, mut rx) = tokio::sync::mpsc::channel(128);
    let mut seats = Vec::new();
    let mut readers = tokio::task::JoinSet::new();
    for uid in 1..=n {
        let ticket = format!("{:032x}", rand::random::<u128>());
        let now = chrono::Utc::now().timestamp();
        let grant = json!({"cmd":"grant","uid":uid,"ticket":ticket,"binding":"trial","expires_at":now+30,"session_until":now+600});
        input.write_all(format!("{grant}\n").as_bytes()).await?;
        let (ws, _) = connect_async(format!("ws://127.0.0.1:{port}/ws")).await?;
        let (mut write, mut read) = ws.split();
        write
            .send(Frame::Text(
                json!({"type":"login","uid":uid,"ticket":ticket}).to_string(),
            ))
            .await?;
        seats.push(write);
        let tx = events.clone();
        readers.spawn(async move {
            while let Some(Ok(frame)) = read.next().await {
                if let Frame::Text(line) = frame {
                    if let Ok(data) = serde_json::from_str::<Value>(&line) {
                        if tx.send(json!({"uid":uid,"data":data})).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
    }
    drop(events);
    loop {
        tokio::select! {
            event=rx.recv()=>if let Some(m)=event{socket.send(Message::Text(m.to_string())).await?}else{break},
            line=lines.next_line()=>if line?.is_none(){break},
            frame=socket.recv()=>{
                let Some(Ok(Message::Text(raw)))=frame else{break};
                let m:Value=serde_json::from_str(&raw)?;
                if let Some(ws)=m["uid"].as_u64().and_then(|uid|uid.checked_sub(1)).and_then(|i|seats.get_mut(i as usize)){
                    ws.send(Frame::Text(json!({"type":"game","data":m["data"]}).to_string())).await?;
                }
            }
        }
    }
    input
        .write_all(b"{\"cmd\":\"stop\",\"reason\":\"trial\"}\n")
        .await?;
    let _ = tokio::time::timeout(Duration::from_secs(2), proc.wait()).await;
    Ok(())
}
