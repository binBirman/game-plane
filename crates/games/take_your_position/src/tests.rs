use crate::{
    card::{Card, Rank, Suit},
    event::Event,
    logic::{TakeYourPosition, TakeYourPositionConfig},
    rules::build_players,
    state::{GameState, Phase},
};
use game_sdk::{ActionOutcome, GameLogic};
use serde_json::json;
use std::time::{Duration, Instant};

fn make(preset: &str) -> TakeYourPosition {
    let players: Vec<_> = (1..=5).map(|uid| protocol::PlayerInit { uid, bot:false }).collect();
    let mut game = TakeYourPosition::new(
        &players,
        &TakeYourPositionConfig {
            timer_preset: Some(preset.into()),
        },
    );
    assert!(!game.players_ready(&[1, 2, 3, 4]));
    assert!(game.players_ready(&[1, 2, 3, 4, 5]));
    assert!(!game.players_ready(&[1, 2, 3, 4, 5]));
    game
}

#[test]
fn ranking_and_all_posterior_scores() {
    let mut state = GameState::new(build_players(&[1, 2, 3, 4, 5]));
    state.table = vec![
        (4, Suit::Diamond),
        (2, Suit::Heart),
        (3, Suit::Club),
        (1, Suit::Spade),
    ]
    .into_iter()
    .map(|(uid, suit)| {
        (
            uid,
            Card {
                suit,
                rank: Rank::A,
            },
        )
    })
    .collect();
    state.table.push((
        5,
        Card {
            suit: Suit::Spade,
            rank: Rank::K,
        },
    ));
    for (order, points) in [
        (vec![1, 2, 3, 4, 5], 2),
        (vec![1, 2, 3, 5, 4], 1),
        (vec![1, 2, 4, 5, 3], 0),
        (vec![1, 3, 4, 5, 2], -1),
        (vec![2, 3, 4, 5, 1], -2),
        (vec![], 0),
    ] {
        state.players[0].posterior_prediction = Some(order);
        let Event::RoundResult {
            ranking,
            posterior_score,
            cards,
            ..
        } = state.finish_round()
        else {
            panic!()
        };
        assert_eq!(ranking, [1, 2, 3, 4, 5]);
        assert_eq!(cards, [(0, 0), (1, 0), (3, 0), (2, 0), (0, 12)]);
        assert_eq!(posterior_score, [points, 0, 0, 0, 0]);
    }
}

#[test]
fn deadlines_preserve_reserve_and_finish_without_input() {
    let mut game = make("300+0");
    assert_eq!(game.state.players[0].time_a_ms, 300000);
    assert_eq!(game.state.players[0].time_b_ms, 0);
    for _ in 0..35 {
        for p in &mut game.state.players {
            if p.thinking_since.is_some() {
                p.thinking_since = Some(Instant::now() - Duration::from_secs(301));
            }
        }
        assert!(game.tick_changed());
    }
    assert_eq!(game.state.phase, Phase::End);
    assert!(!game.tick_changed());
    assert_eq!(game.state.round, 5);
    let events = game.snapshot(Some(1))["pending_events"].clone();
    assert_eq!(
        events
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "GameEnded")
            .count(),
        1
    );
    let mut timed = make("30+60");
    timed.state.players[0].thinking_since = Some(Instant::now() - Duration::from_secs(32));
    let uid = timed.state.players[0].uid;
    assert!(matches!(
        timed.handle_action(uid, json!({"action":"predict","rank":null})),
        ActionOutcome::Ok
    ));
    assert_eq!(timed.state.players[0].time_a_ms, 30000);
    assert!((57000..=58000).contains(&timed.state.players[0].time_b_ms));
}

#[test]
fn unlimited_turns_and_hidden_cards() {
    let mut game = make("unlimited");
    let ids: Vec<_> = game.state.players.iter().map(|p| p.uid).collect();
    let mut cards = std::collections::HashSet::new();
    for p in &game.state.players {
        let others: Vec<_> = p.hand.iter().filter(|c| c.suit != Suit::Spade).collect();
        assert_eq!(others.len(), 4);
        assert_eq!(others.iter().filter(|c| c.rank.as_code() < 7).count(), 2);
        for c in &p.hand {
            assert!(cards.insert((c.rank.as_code(), c.suit.as_code())));
        }
    }
    assert_eq!(cards.len(), 25);
    game.state.players[0].thinking_since = Some(Instant::now() - Duration::from_secs(3600));
    assert!(!game.tick_changed());
    assert_eq!(game.snapshot(None)["times"], json!([]));
    assert!(matches!(
        game.handle_action(ids[1], json!({"action":"predict","rank":1})),
        ActionOutcome::Reject(_)
    ));
    assert!(matches!(
        game.handle_action(ids[0], json!({"action":"predict","rank":257})),
        ActionOutcome::Reject(_)
    ));
    for uid in &ids {
        assert!(matches!(
            game.handle_action(*uid, json!({"action":"predict","rank":1})),
            ActionOutcome::Ok
        ));
    }
    for uid in &ids {
        assert!(matches!(
            game.handle_action(*uid, json!({"action":"play_card","card_index":0})),
            ActionOutcome::Ok
        ));
    }
    let snapshot = game.snapshot(Some(ids[0]));
    assert_eq!(snapshot["hand"].as_array().unwrap().len(), 4);
    assert_eq!(snapshot["table"], json!([]));
    for i in 1..5 {
        assert_eq!(snapshot["committed"][i][1], json!({"hidden":true}));
    }
    assert!(matches!(
        game.handle_action(
            ids[0],
            json!({"action":"draft_posterior","assignments":{"1":2}})
        ),
        ActionOutcome::Ok
    ));
    assert!(matches!(
        game.handle_action(ids[1], json!({"action":"posterior_predict","rank_list":[]})),
        ActionOutcome::Reject(_)
    ));
    assert!(matches!(
        game.handle_action(
            ids[0],
            json!({"action":"posterior_predict","rank_list":ids})
        ),
        ActionOutcome::Ok
    ));
    assert_eq!(game.state.start_player, 4);
    assert_eq!(game.state.round, 1);
}
