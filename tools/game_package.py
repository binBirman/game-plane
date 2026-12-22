"""Pack bundled clients or validate a trusted administrator's ZIP into a private draft."""
import base64
import json
import os
import platform
import re
import stat
import sys
import zipfile
from pathlib import Path


def require(ok, message):
    if not ok:
        raise ValueError(message)


def build(dist, game):
    root = Path("crates/games") / game / "package"
    manifest = json.loads((root / "manifest.json").read_text("utf8"))
    html = (root / "client/index.html").read_text("utf8")
    for marker, src in (("STYLE", Path("crates/lobby/static/style.css")),
                        ("CARDS", Path("crates/lobby/static/card-render.js")),
                        ("GAME", root / "client/game.js")):
        html = html.replace("/*" + marker + "*/", "" if marker == "CARDS" and game == "tictactoe" else src.read_text("utf8"))
    with zipfile.ZipFile(dist / (game + "-" + manifest["version"] + ".zip"), "w", zipfile.ZIP_DEFLATED) as z:
        for name in ("manifest.json", "rules.md", "cover.png"):
            z.write(root / name, name)
        z.write(dist / game, manifest["server"])
        z.writestr(manifest["client"], html)


def inspect(archive):
    items = archive.infolist()
    require(1 <= len(items) <= 128 and sum(i.file_size for i in items) <= 64 << 20, "解压大小或文件数量超限")
    names = set()
    for i in items:
        path = i.filename.rstrip("/")
        require(re.fullmatch(r"[A-Za-z0-9_./-]+", path) and not set(path.split("/")) & {"", ".", ".."}
                and path not in names and stat.S_IFMT(i.external_attr >> 16) in (0, stat.S_IFREG, stat.S_IFDIR)
                and not i.flag_bits & 1, "非法路径、重复文件、链接或加密条目")
        names.add(path)

    def read(path, limit):
        require(0 < archive.getinfo(path).file_size <= limit, "资源大小超限或为空")
        return archive.read(path)

    m = json.loads(read("manifest.json", 32768))
    require(re.fullmatch("[a-z][a-z0-9_]{0,47}", m["id"]), "游戏编号格式错误")
    require(re.fullmatch(r"(0|[1-9]\d{0,7})(\.(0|[1-9]\d{0,7})){2}", m["version"]), "版本格式错误")
    require(type(m["protocol_version"]) is int and m["protocol_version"] == 1, "需要协议版本 1")
    require(all(type(m[k]) is int for k in ("min_players", "max_players"))
            and 1 <= m["min_players"] <= m["max_players"] <= 32, "人数范围应在 1–32")
    require(all(isinstance(m.get(k, ""), str) and len(m.get(k, "")) <= 500 for k in ("name","author","description"))
            and m.get("name","").strip(), "名称或介绍无效")
    require(type(m.get("estimated_minutes",0)) is int and 0 <= m.get("estimated_minutes",0) <= 10080, "预计分钟数无效")
    require(type(m.get("max_bots",0)) is int and 0 <= m.get("max_bots",0) < m["max_players"], "机器人数量必须保留至少一个真人席位")
    fields = m.get("settings", [])
    require(type(fields) is list and len(fields) <= 20, "设置项过多")
    keys = set()
    for f in fields:
        require(re.fullmatch("[a-z][a-z0-9_]{0,39}", f["key"]) and f["key"] not in keys
                and isinstance(f["label"], str) and f["type"] in ("select","radio","switch","number"), "设置字段错误")
        require(f["key"]!="timer_preset" or m["id"]=="take_your_position", "timer_preset 为 TYP 保留字段")
        keys.add(f["key"])
        if f["type"] in ("select","radio"):
            require(isinstance(f["options"],list) and 1<=len(f["options"])<=50 and
                    all(type(x) in (str,int) for x in f["options"]), "设置选项无效")
        if f["type"]=="number":
            require(type(f.get("min",0)) is int and type(f.get("max",0)) is int,"数值范围无效")
    require(m["server"].startswith("server/") and m["client"].startswith("client/"), "入口路径错误")
    binary = read(m["server"], 48 << 20)
    require(binary[:6] == b"\x7fELF\x02\x01" and int.from_bytes(binary[18:20],"little") ==
            {"x86_64":62,"AMD64":62,"aarch64":183}.get(platform.machine()), "需要匹配服务器架构的 64 位 Linux ELF")
    html = read(m["client"], 2 << 20).decode("utf8")
    require("<script" in html and "ready" in html, "客户端必须是单文件 HTML，且发送 ready")
    require(all(i.is_dir() or not i.filename.startswith("client/") or i.filename==m["client"] for i in items),
            "请先将客户端 JS、CSS 和图片内联进 HTML")
    meta = {k:m[k] for k in ("id","version","name","min_players","max_players","author","description","estimated_minutes","max_bots","protocol_version") if k in m}
    meta.update(type=m["id"],settings=fields,variants=[],rules=read(m["rules"],65536).decode("utf8") if m.get("rules") else "")
    if m.get("cover"):
        cover = read(m["cover"],512*1024)
        fmt = "png" if cover.startswith(b"\x89PNG\r\n\x1a\n") else "jpeg" if cover.startswith(b"\xff\xd8\xff") else "webp" if cover[:4]==b"RIFF" and cover[8:12]==b"WEBP" else None
        require(fmt, "封面格式错误")
        meta["cover"]="data:image/"+fmt+";base64,"+base64.b64encode(cover).decode()
    return meta, html, binary


if __name__=="__main__":
    if sys.argv[1]=="build":
        for game in ("tictactoe","take_your_position"):
            build(Path(sys.argv[2]),game)
    else:
        try:
            with zipfile.ZipFile(sys.argv[1]) as archive:
                meta, html, binary = inspect(archive)
            with open(sys.argv[2],"xb") as output:
                output.write(binary)
            os.chmod(sys.argv[2],0o755)
            print(json.dumps([meta,html]))
        except Exception as exc:
            sys.exit(str(exc)[:200])

