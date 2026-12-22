"""Run after cargo build --workspace. Uses a disposable local database."""
import json
import os
from pathlib import Path
import secrets
import socket
import sqlite3
import subprocess
import tempfile
import time
from urllib.error import HTTPError
from urllib.request import build_opener, ProxyHandler, Request

from ws_client import handshake, send_text, recv_text

BIN = Path(os.environ.get("CARGO_TARGET_DIR", "target")).resolve() / "debug"
EXT = ".exe" if os.name == "nt" else ""
HOST = "127.0.0.1"
http = build_opener(ProxyHandler({}))


def check_friends(api, a, b, outsider):
    def social(token):
        return api("friends", token, read=True)

    def action(token, op, uid, room=None, error=None):
        api("friends", token, dict(action=op, uid=uid, room_id=room), error)

    private = dict(game_type="tictactoe", friends_only=True)
    api("rooms", a, private, "INVALID_PARAMS")
    rid = api("rooms", a, dict(game_type="tictactoe"))["room_id"]
    action(a, "request", 2, rid, "INVALID_PARAMS")
    api(f"rooms/{rid}/join", b)
    for op in ("cancel", "decline", "accept"):
        action(a, "request", 2, rid)
        assert social(b)["requests"][0]["incoming"]
        action(a, "accept", 2, error="INVALID_PARAMS")
        if op == "cancel":
            action(a, op, 2)
        else:
            action(b, op, 1)
    for token in (a, b):
        api(f"rooms/{rid}/leave", token)
    assert social(a)["friends"][0]["uid"] == 2
    assert social(b)["friends"][0]["status"] == "idle"
    rid = api("rooms", a, private)["room_id"]
    path = f"rooms/{rid}"
    assert social(b)["friends"][0]["room_id"] == rid
    assert not any(r["room_id"] == rid for r in api("rooms", outsider, read=True)["rooms"])
    for suffix in ("", "/package", "/join"):
        api(path + suffix, outsider, error="ROOM_NOT_FOUND", read=suffix != "/join")
    action(a, "invite", 3, rid, "INVALID_PARAMS")
    action(a, "invite", 2, rid)
    assert social(b)["invites"][0]["room_id"] == rid
    action(b, "ignore", 1, rid)
    assert not social(b)["invites"]
    action(a, "invite", 2, rid)
    assert api(path + "/join", b)["friends_only"]
    assert not social(b)["invites"]
    action(b, "remove", 1)
    assert not social(a)["friends"]
    assert api(path, b, read=True)["friends_only"]
    api(path + "/leave", a)
    assert api(path, b, read=True)["host_uid"] == 2
    api(path + "/join", a, error="ROOM_NOT_FOUND")
    api(path + "/leave", b)
    print("PASS friends, invites and private rooms")


def test_tickets():
    with socket.socket() as probe:
        probe.bind((HOST, 0))
        port = probe.getsockname()[1]

    def post(path, token, body=None, error=None, *, read=False):
        req = Request(f"http://{HOST}:{port}/api/{path}", None if read else json.dumps(body or {}).encode(),
                      {"Authorization": "Bearer " + token, "Content-Type": "application/json"})
        try:
            with http.open(req, timeout=4) as response:
                assert not error, path
                return json.load(response)
        except HTTPError as exc:
            detail = json.load(exc)["error"]
            assert detail["code"] == error, detail

    def connect(key, uid=1, expected="login_ok", kind="login"):
        sock = handshake(HOST, port, f"/ws/{instance}")
        send_text(sock, json.dumps(dict(type=kind, uid=uid, ticket=key), separators=(",", ":")))
        response = json.loads(recv_text(sock))
        assert response.get("code", response["type"]) == expected, response
        if expected == "login_ok":
            assert json.loads(recv_text(sock))["type"] == "snapshot"
            return sock
        sock.close()

    def disconnected(sock):
        try:
            assert sock.recv(1) == b""
        except ConnectionResetError:
            pass
        sock.close()

    with tempfile.TemporaryDirectory() as tmp:
        env = dict(os.environ, LOBBY_BIND=f"{HOST}:{port}", LOBBY_DATABASE_URL="sqlite://test.db?mode=rwc",
                   LOBBY_GAMES_TOML="", LOBBY_GAME_BIN=str(BIN / ("tictactoe" + EXT)))
        def start_lobby():
            server = subprocess.Popen([BIN / ("lobby" + EXT)], env=env, cwd=tmp, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            for _ in range(100):
                try:
                    with socket.create_connection((HOST, port), timeout=.2):
                        return server
                except OSError:
                    time.sleep(.05)
            server.terminate()
            raise RuntimeError("Lobby startup failed")

        proc = start_lobby()
        try:
            db = sqlite3.connect(Path(tmp) / "test.db")
            tokens = [secrets.token_hex(32) for _ in range(5)]
            with db:
                for uid in [1, 2, 3]:
                    db.execute("INSERT INTO users(id,username,nickname,password_hash) VALUES(?,?,?,?)",
                               (uid, str(uid), str(uid), "fixture"))
                for token, uid, ttl in zip(tokens, [1, 2, 3, 1, 1], [300, 300, 300, -5, 300]):
                    db.execute("INSERT INTO sessions(token,user_id,expires_at) VALUES(?,?,strftime('%Y-%m-%dT%H:%M:%SZ','now',?))",
                               (token, uid, f"{ttl} seconds"))
            db.close()
            a, b, outsider, expired, other = tokens
            assert post("friends/2", a, read=True) == {"uid": 2, "nickname": "2"}
            assert post("friends/1", a, read=True) is None
            assert post("friends/999", a, read=True) is None
            for uid in (1, 999):
                post("friends", a, dict(action="request", uid=uid), "INVALID_PARAMS")
            post("friends", a, dict(action="request", uid=2))
            proc.terminate()
            proc.wait(timeout=5)
            proc = start_lobby()
            assert post("friends", other, read=True)["requests"] == [dict(uid=2, nickname="2", incoming=False)]
            assert post("friends", b, read=True)["requests"] == [dict(uid=1, nickname="1", incoming=True)]
            post("friends", b, dict(action="request", uid=1), "INVALID_PARAMS")
            post("friends", other, dict(action="cancel", uid=2))
            assert not post("friends", b, read=True)["requests"]
            post("friends", b, dict(action="request", uid=1))
            post("friends", a, dict(action="accept", uid=2))
            assert post("friends", b, read=True)["friends"][0]["uid"] == 1
            post("friends", a, dict(action="remove", uid=2))
            print("PASS UID search, persistent requests across restart and sessions")
            check_friends(post, a, b, outsider)
            bot_room = post("rooms", a, {"game_type":"tictactoe"})["room_id"]
            bots=f"rooms/{bot_room}/bots"
            post(bots,b,dict(seat=1,add=True),"NOT_HOST")
            post(bots,a,dict(seat=0,add=True),"INVALID_PARAMS")
            post(bots,a,dict(seat=1,add=True))
            post(f"rooms/{bot_room}/join", b, error="ROOM_FULL")
            post(bots,a,dict(seat=1,add=False))
            post(bots,a,dict(seat=1,add=True))
            instance=post(f"rooms/{bot_room}/start",a)["instance_id"]
            post(bots,a,dict(seat=1,add=False),"ROOM_NOT_WAITING")
            for _ in range(100):
                try:
                    key=post(f"instances/{instance}/ticket",a)["ticket"]
                    break
                except AssertionError:
                    time.sleep(.05)
            with connect(key) as ws:
                for move in [0,1,3]:
                    send_text(ws,json.dumps(dict(type="game",data=dict(action="move",cell=move))))
                    snap=json.loads(recv_text(ws))["state"]
                    assert snap["players"]==[1,-2] and snap["board"][move]==1
                    result=json.loads(recv_text(ws))["state"]
                    assert result["board"][4]==-2
                assert result["winner"]==-2, result
            for _ in range(80):
                db = sqlite3.connect(Path(tmp) / "test.db")
                row=db.execute("SELECT members,summary FROM match_history WHERE instance=?",(instance,)).fetchone()
                db.close()
                if row: break
                time.sleep(.05)
            assert row and json.loads(row[0])==[1] and json.loads(row[1])["winner"]==-2
            post(bots,a,dict(seat=1,add=False))
            post(bots,a,dict(seat=1,add=True))
            post(f"rooms/{bot_room}/leave",a)
            db=sqlite3.connect(Path(tmp)/"test.db")
            assert db.execute("SELECT count(*) FROM room_bots WHERE room_id=?",(bot_room,)).fetchone()==(0,)
            db.close()
            print("PASS bot permissions, capacity, moves, result, human-only history")
            room = post("rooms", a, {"game_type": "tictactoe"})["room_id"]
            post(f"rooms/{room}/join", b)
            instance = post(f"rooms/{room}/start", a)["instance_id"]
            endpoint = f"instances/{instance}/ticket"
            for _ in range(100):
                try:
                    key = post(endpoint, a)["ticket"]
                    break
                except AssertionError as err:
                    if "INSTANCE_NOT_READY" not in str(err):
                        raise
                    time.sleep(.05)
            assert key != a
            post(endpoint, outsider, error="NOT_IN_ROOM")
            post(endpoint, expired, error="INVALID_CREDENTIALS")
            connect(key, 2, "INVALID_SESSION")
            first = connect(key)
            connect(key, expected="INVALID_SESSION")
            second = connect(post(endpoint, a)["ticket"], kind="reconnect")
            disconnected(first)
            pending = post(endpoint, a)["ticket"]
            post("logout", a)
            disconnected(second)
            connect(pending, expected="INVALID_SESSION")
            post(endpoint, a, error="INVALID_CREDENTIALS")
            with connect(post(endpoint, other)["ticket"]) as live:
                send_text(live, '{"type":"game","data":{"action":"move","cell":4}}')
                assert json.loads(recv_text(live))["state"]["board"][4] == 1
                post(f"rooms/{room}/leave", other)
                disconnected(live)
            print("PASS: membership, expiry, uid, replay, reconnect, logout, second session, move, leave")
        finally:
            proc.terminate()
            proc.wait(timeout=5)
            # Allow the child to observe stdin EOF before Windows removes its cwd.
            time.sleep(.3)


if __name__ == "__main__":
    test_tickets()
