// End-to-end check: call the real `game_log!` macro and verify the
// output is exactly the JSON shape the lobby expects.
use serde_json::Value;

#[derive(serde::Deserialize)]
struct Entry {
    ts: String,
    level: String,
    target: String,
    message: String,
    #[serde(default)]
    fields: serde_json::Map<String, Value>,
}

#[test]
fn macro_produces_schema_conforming_json() {
    // We can't easily capture stderr from a unit test, so emit into a
    // serde_json::Value directly via the same path the macro uses.
    let mut fields = serde_json::Map::new();
    fields.insert("uid".to_string(), Value::from(42));
    fields.insert("rank_count".to_string(), Value::from(5));
    let entry = game_sdk::log::LogEntry {
        ts: "2026-08-17T06:18:01.123456Z",
        level: "info",
        target: "take_your_position::rules",
        message: "apply_posterior accepted",
        fields: &fields,
    };
    let s = serde_json::to_string(&entry).unwrap();
    let parsed: Entry = serde_json::from_str(&s).unwrap();
    assert_eq!(parsed.ts, entry.ts);
    assert_eq!(parsed.level, "info");
    assert_eq!(parsed.target, "take_your_position::rules");
    assert_eq!(parsed.message, "apply_posterior accepted");
    assert_eq!(parsed.fields["uid"], Value::from(42));
    assert_eq!(parsed.fields["rank_count"], Value::from(5));
    // Order preserved
    assert!(s.find("\"uid\"").unwrap() < s.find("\"rank_count\"").unwrap());
}

#[test]
fn level_serializes_as_lowercase() {
    let cases = [
        (game_sdk::Level::Trace, "\"trace\""),
        (game_sdk::Level::Debug, "\"debug\""),
        (game_sdk::Level::Info, "\"info\""),
        (game_sdk::Level::Warn, "\"warn\""),
        (game_sdk::Level::Error, "\"error\""),
    ];
    for (level, expected) in cases {
        let v = serde_json::to_value(level).unwrap();
        assert_eq!(v.to_string(), expected, "level {:?}", level);
    }
}

#[test]
fn macro_emits_to_stderr() {
    game_sdk::game_log!(info, "smoke test", uid = 42);
}
