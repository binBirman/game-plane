"""Five real WS clients through the lobby. Run after cargo build --workspace."""
import json
from urllib.error import HTTPError
import os
from pathlib import Path
import secrets
import socket
import sqlite3
import subprocess
import tempfile
import time
from urllib.request import build_opener, ProxyHandler, Request
from ws_client import handshake, send_text, recv_text

BIN = Path(os.environ.get("CARGO_TARGET_DIR", "target")).resolve() / "debug"
EXT = ".exe" if os.name == "nt" else ""
HOST = "127.0.0.1"


def test_typ():
    with socket.socket() as probe:
        probe.bind((HOST, 0))
        port = probe.getsockname()[1]
    http = build_opener(ProxyHandler({}))
    tokens = {u: secrets.token_hex(32) for u in range(1, 6)}
    sockets = {}

    def api(uid, path, payload=None):
        req = Request(f"http://{HOST}:{port}/api/{path}",
                      None if payload is None else json.dumps(payload).encode(),
                      {"Authorization": "Bearer " + tokens[uid], "Content-Type": "application/json"})
        with http.open(req, timeout=5) as response:
            return json.load(response)

    def snapshot(sock):
        msg = json.loads(recv_text(sock))
        assert msg["type"] == "snapshot", msg.get("message")
        return msg["state"]

    def action(uid, kind, **fields):
        send_text(sockets[uid], json.dumps({"type": "game", "data": dict(action=kind, **fields)}, separators=(",", ":")))
        return receive_all()

    def receive_all():
        states = {u: snapshot(s) for u, s in sockets.items()}
        first = states[1]
        for uid, state in states.items():
            for key in ["phase", "round", "scores", "current_player", "pending_events"]:
                assert state[key] == first[key]
            for owner, card in state["committed"]:
                if owner != uid and card:
                    assert card == {"hidden": True}
        return first

    def connect(uid):
        ticket = api(uid, f"instances/{instance}/ticket", {})["ticket"]
        sock = handshake(HOST, port, f"/ws/{instance}")
        send_text(sock, json.dumps(dict(type="login", uid=uid, ticket=ticket), separators=(",", ":")))
        assert json.loads(recv_text(sock))["type"] == "login_ok"
        sockets[uid] = sock

    with tempfile.TemporaryDirectory() as tmp:
        game = (BIN / ("take_your_position" + EXT)).as_posix()
        config = Path(tmp, "games.toml")
        config.write_text(f'[[games]]\ntype="take_your_position"\nname="TYP"\nbinary="{game}"\nmin_players=5\nmax_players=5\nenabled=true\n', encoding="utf8")
        env = dict(os.environ, LOBBY_BIND=f"{HOST}:{port}", LOBBY_GAMES_TOML=str(config),
                   LOBBY_DATABASE_URL="sqlite://typ.db?mode=rwc")
        lobby = subprocess.Popen([BIN / ("lobby" + EXT)], cwd=tmp, env=env, stdout=subprocess.DEVNULL)
        try:
            for _ in range(200):
                try:
                    with socket.create_connection((HOST, port), timeout=.2):
                        break
                except OSError:
                    time.sleep(.05)
            db = sqlite3.connect(Path(tmp, "typ.db"))
            with db:
                for uid, token in tokens.items():
                    db.execute("INSERT INTO users(id,username,nickname,password_hash) VALUES(?,?,?,?)",
                               (uid, str(uid), str(uid), "fixture"))
                    db.execute("INSERT INTO sessions(token,user_id,expires_at) VALUES(?,?,datetime('now','+10 minutes'))", (token, uid))
            db.close()
            for preset in ("unlimited", "1+0"):
                room = api(1, "rooms", dict(game_type="take_your_position", timer_preset=preset))["room_id"]
                try:
                    api(1,f"rooms/{room}/bots",dict(seat=1,add=True))
                    raise AssertionError("TYP did not declare bot support")
                except HTTPError as exc:
                    assert json.load(exc)["error"]["code"]=="INVALID_PARAMS"
                for u in range(2, 6):
                    api(u, f"rooms/{room}/join", {})
                instance = api(1, f"rooms/{room}/start", {})["instance_id"]
                for _ in range(100):
                    if api(1, f"rooms/{room}")["status"] == "Running":
                        break
                    time.sleep(.05)
                for u in tokens:
                    connect(u)
                    if u < 5:
                        assert snapshot(sockets[u])["phase"] == "waiting_all"
                state = receive_all()
                assert state["phase"] == "prior_prediction"
                if preset == "unlimited":
                    assert state["times"] == []
                    leaders = set()
                    for rnd in range(5):
                        leader = state["start_player"]
                        leaders.add(leader)
                        for _ in range(5):
                            state = action(state["current_player"], "predict", rank=None)
                        assert state["phase"] == "play"
                        for uid in tokens:
                            state = action(uid, "play_card", card_index=0)
                        assert state["table"] == [] and state["phase"] == "posterior_prediction"
                        state = action(leader, "draft_posterior", assignments={"1": 1})
                        assert state["posterior_draft"] == {"1": 1}
                        state = action(leader, "posterior_predict", rank_list=list(tokens))
                        assert state["round"] == rnd + 1
                    assert len(leaders) == 5 and state["is_over"]
                    assert state["pending_events"][-1]["kind"] == "GameEnded"
                    assert len([e for e in state["pending_events"] if e["kind"] == "RoundResult"]) == 5
                    for _ in range(50):
                        if api(1, f"rooms/{room}")["status"] == "Finished":
                            break
                        time.sleep(.05)
                    assert api(1, f"rooms/{room}")["status"] == "Finished"
                    history = api(1,"account/profile")["history"]
                    assert history[0]["instance"] == instance and history[0]["version"] == "1.0.0"
                    assert history[0]["summary"]["scores"] == state["scores"]
                    assert len([e for e in history[0]["summary"]["events"] if e["kind"]=="RoundResult"]) == 5
                    pkg = api(1,f"rooms/{room}/package")
                    assert "renderCardBoard" in pkg["html"] and "lobby_token" not in pkg["html"]
                    assert pkg["game"]["settings"][0]["key"] == "timer_preset"
                else:
                    assert receive_all()["current_player"] != state["current_player"]
                for s in sockets.values():
                    s.close()
                sockets.clear()
                print("PASS TYP", preset)
        finally:
            for s in sockets.values():
                s.close()
            lobby.terminate()
            lobby.wait(timeout=10)
            time.sleep(.3)


if __name__ == "__main__":
    test_typ()
