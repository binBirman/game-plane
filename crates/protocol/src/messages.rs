use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlayerInit {
    pub uid: i64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bot: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum GameCommand {
    Start,
    Stop {
        reason: String,
    },
    Grant {
        uid: i64,
        ticket: String,
        expires_at: i64,
        session_until: i64,
        binding: String,
    },
    Revoke {
        uid: i64,
        binding: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LobbyInit {
    pub room_id: i64,
    pub game_type: String,
    pub listen: String,
    pub players: Vec<PlayerInit>,
    /// Optional game-specific config (forwarded as-is to the game).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<serde_json::Value>,
}
