"""Run with python -B tools/test_game_package.py [dist/gameplane-0.8.0]."""
from io import BytesIO
import json
from pathlib import Path
import sys
import zipfile
from game_package import inspect


def fixture(**overrides):
    m = dict(id="demo", name="Demo", version="1.0.0", protocol_version=1,
             min_players=2, max_players=4, server="server/demo", client="client/index.html")
    m.update(overrides)
    stream = BytesIO()
    with zipfile.ZipFile(stream, "w") as z:
        z.writestr("manifest.json", json.dumps(m))
        z.writestr("server/demo", b"plain text")
        z.writestr("client/index.html", "<script>parent.postMessage({type:'ready'},'*')</script>")
        if "extra" in overrides:
            z.writestr(overrides["extra"], "invalid")
    return zipfile.ZipFile(stream)


for values, message in [
    ({"extra": "../file"}, "非法路径"), ({"id": "bad id"}, "游戏编号"),
    ({"version": "1.2"}, "版本格式"), ({"protocol_version": 2}, "协议版本"),
    ({"min_players": 9}, "人数范围"), ({"max_bots":4},"机器人数量"), ({"settings": [{}]}, "key"), ({}, "Linux ELF")
]:
    with fixture(**values) as archive:
        try:
            inspect(archive)
        except (ValueError, KeyError) as e:
            assert message in str(e), e
        else:
            raise AssertionError(values)
print("PASS invalid package checks")
if len(sys.argv)>1:
    for game in ("tictactoe","take_your_position"):
        manifest = json.loads((Path("crates/games")/game/"package/manifest.json").read_text("utf8"))
        archive = Path(sys.argv[1]) / (game+"-"+manifest["version"]+".zip")
        with zipfile.ZipFile(archive) as z:
            meta,html,binary=inspect(z)
            assert meta["type"]==game and meta["rules"] and meta["cover"]
            assert "lobby_token" not in html and "/*GAME*/" not in html
            assert binary==(archive.parent/game).read_bytes()
        import struct
        cover = Path("crates/games")/game/"package/cover.png"
        assert struct.unpack(">II",cover.read_bytes()[16:24]) == (900,1200)
        assert meta.get("max_bots",0)==int(game=="tictactoe")
        print("PASS",archive.name)

