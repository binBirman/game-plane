"""Isolated admin and player account checks. Run after cargo build --workspace."""
import json
import sqlite3
from ws_client import handshake,send_text,recv_text
import os
import secrets
import subprocess
import socket
import tempfile
import time
from pathlib import Path
from urllib.request import Request, build_opener, ProxyHandler
from urllib.error import HTTPError

BIN = Path(os.environ.get("CARGO_TARGET_DIR", "target")).resolve() / "debug"
EXT = ".exe" if os.name == "nt" else ""


def run(tmp, mode):
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    base = f"http://127.0.0.1:{port}"
    env = dict(os.environ, LOBBY_ADMIN_ACCESS=mode, LOBBY_BIND=f"127.0.0.1:{port}",
               LOBBY_POW_DIFFICULTY="0", LOBBY_GAMES_TOML="", LOBBY_DATABASE_URL="sqlite://test.db?mode=rwc",
               LOBBY_GAME_BIN=str(BIN / ("tictactoe" + EXT)), LOBBY_RL_LOGIN_PER_MIN="40")
    http = build_opener(ProxyHandler({}))
    cookie = ""

    def api(path, body=None, status=200, token="", extra=None):
        nonlocal cookie
        headers = {"Origin": base, "X-Gameplane-Admin": "1", "Content-Type": "application/json"}
        if token:
            headers["Authorization"] = "Bearer " + token
        elif cookie and path.startswith("admin/"):
            headers["Cookie"] = cookie
        headers.update(extra or {})
        req = Request(base + "/api/" + path, None if body is None else json.dumps(body).encode(), headers)
        try:
            resp = http.open(req, timeout=10)
        except HTTPError as exc:
            resp = exc
        with resp:
            data = json.load(resp)
            assert resp.status == status, (path, resp.status, status, data.get("error"))
            if resp.headers.get("Set-Cookie"):
                cookie = resp.headers["Set-Cookie"].split(";")[0]
            return data

    proc = subprocess.Popen([BIN / ("lobby" + EXT)], cwd=tmp, env=env, stdout=subprocess.DEVNULL)
    try:
        for _ in range(200):
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=.2):
                    break
            except OSError:
                time.sleep(.05)
        with http.open(base + "/admin/") as page:
            assert "管理中心" in page.read().decode()
        proxy = {"X-Forwarded-Proto": "https", "X-Real-IP": "203.0.113.5"}
        api("admin/session", status=401 if mode == "public" else 403, extra=proxy)
        proxy["X-Real-IP"] = "192.168.2.3"
        api("admin/session", status=403 if mode == "localhost" else 401, extra=proxy)
        api("admin/session", status=403, extra={"X-Forwarded-Proto": "http"})
        if mode != "public":
            return
        initial = Path(tmp, "admin-initial-password")
        if os.name == "posix":
            assert initial.stat().st_mode & 0o777 == 0o600
        old = initial.read_text().strip()
        new = secrets.token_hex(16)
        login = dict(username="admin", password=old)
        api("admin/login", login, 403, extra={"Origin": "https://other.invalid"})
        assert api("admin/login", login)["must_change"]
        api("admin/overview", status=403)
        api("admin/action", dict(action="ban", id=1), 403)
        api("admin/password", dict(current=old, password=new, confirm=new))
        assert not initial.exists()
        api("admin/overview", status=401)
        login["password"] = new
        assert not api("admin/login", login)["must_change"]

        def action(name, uid, status=200):
            return api("admin/action", dict(action=name, id=uid), status)

        def overview():
            return api("admin/overview")

        def player(name, pwd):
            return dict(username=name, nickname=name, password=pwd, captcha={"challenge": "local", "nonce": "0"})

        a, b = player("alice", "fixtureA1"), player("bob", "fixtureB1")
        uid = api("register", a)["uid"]
        api("register", b)
        token = api("login", a)["token"]
        api("admin/overview", status=401, token=token)
        assert len(overview()["users"]) == 2
        api("password/requests", dict(username="alice"))
        rid = overview()["requests"][0]["id"]
        code = action("approve", rid)["code"]
        action("approve", rid, 400)
        assert code not in json.dumps(overview())
        payload = dict(username="alice", code=code, password="changed-A1", confirm="changed-A1")
        api("password/confirm", payload)
        api("password/confirm", payload, 401)
        api("rooms", status=401, token=token)
        locked = dict(payload, code=action("issue", uid)["code"])
        for _ in range(5):
            api("password/confirm", dict(locked, code="invalid"), 401)
        api("password/confirm", locked, 401)
        assert overview()["requests"][0]["status"] == "locked"
        api("password/requests", dict(username="alice"))
        action("reject", overview()["requests"][0]["id"])
        assert overview()["requests"][0]["status"] == "rejected"
        a["password"] = payload["password"]
        token = api("login", a)["token"]
        api("account/password", dict(current=a["password"], password="another-A1", confirm="another-A1"), token=token)
        a["password"] = "another-A1"
        api("rooms", status=401, token=token)
        action("ban", uid)
        api("login", a, 401)
        action("unban", uid)
        token = api("login", a)["token"]
        action("kick", uid)
        api("rooms", status=401, token=token)
        token = api("login", a)["token"]
        second = api("login", b)["token"]
        assert api("account/profile", token=token)["history"] == []
        api("account/profile", dict(nickname="测试昵称"),token=token)
        assert api("account/profile", token=token)["nickname"] == "测试昵称"
        package=dict(id="tictactoe",version="1.0.0",password=new)
        api("admin/packages",dict(package,action="edit",name="井字棋测试版",rules="## 规则"))
        assert api("games")["games"][0]["name"]=="井字棋测试版"
        trial=api("admin/packages",dict(package,action="test"))
        assert "renderBoard" in trial["html"]
        with handshake("127.0.0.1",port,"/api/admin/trial",f"Origin: {base}\r\nCookie: {cookie}\r\n") as ws:
            send_text(ws,trial["trial"])
            states={}
            while len(states)<2:
                event=json.loads(recv_text(ws))
                if event["data"]["type"]=="snapshot":
                    states[event["uid"]]=event["data"]["state"]
            send_text(ws,json.dumps({"uid":1,"data":{"action":"move","cell":0}}))
            assert json.loads(recv_text(ws))["data"]["state"]["board"][0]==1
        api("admin/action", dict(action="disable", game="tictactoe"))
        assert not api("games")["games"]
        api("rooms", dict(game_type="tictactoe"), 400, token)
        api("admin/action", dict(action="enable", game="tictactoe"))
        room = api("rooms", dict(game_type="tictactoe"), 201, token)["room_id"]
        assert not api(f"rooms/{room}/package",token=second)["html"]
        api("admin/packages",dict(package,action="delete"),400)
        # A second release fixture without any dependency on administrator/root permissions.
        with sqlite3.connect(Path(tmp,"test.db")) as conn:
            conn.execute("""INSERT INTO packages(id,version,meta,binary,client,builtin,active,tested)
                SELECT id,'1.1.0',json_set(meta,'$.version','1.1.0'),binary,client,1,0,1 FROM packages WHERE id='tictactoe'""")
        conn.close()
        api("admin/packages",dict(package,version="1.1.0",action="publish"))
        assert api("games")["games"][0]["version"]=="1.1.0"
        assert api(f"rooms/{room}/package",token=token)["game"]["version"]=="1.0.0"
        api("admin/packages",dict(package,action="publish"))
        assert api("games")["games"][0]["version"]=="1.0.0"
        api(f"rooms/{room}/join", {}, token=second)
        for operation in ("stop", "destroy"):
            instance = api(f"rooms/{room}/start", {}, token=token)["instance_id"]
            for _ in range(50):
                if overview()["rooms"][0]["status"] == "Running":
                    break
                time.sleep(.05)
            assert overview()["instances"][0]["id"] == instance
            action(operation, instance if operation == "stop" else room)
            assert not overview()["instances"]
        assert not overview()["rooms"]
        api("admin/packages",dict(package,action="delete"))
        assert not api("games")["games"]
        api("admin/logout", {})
        api("admin/overview", status=401)
    finally:
        proc.terminate()
        proc.wait(timeout=10)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        for mode in ("public", "lan", "localhost"):
            run(tmp, mode)
            print("PASS", mode)
