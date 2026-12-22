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


def test_tickets():
    with socket.socket() as probe:
        probe.bind((HOST, 0))
        port = probe.getsockname()[1]

    def post(path, token, body=None, error=None):
        req = Request(f"http://{HOST}:{port}/api/{path}", json.dumps(body or {}).encode(),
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
        proc = subprocess.Popen([BIN / ("lobby" + EXT)], env=env, cwd=tmp, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            for _ in range(100):
                try:
                    with socket.create_connection((HOST, port), timeout=.2):
                        break
                except OSError:
                    time.sleep(.05)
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
