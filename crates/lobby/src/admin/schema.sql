CREATE TABLE IF NOT EXISTS admin_account (
 id INTEGER PRIMARY KEY CHECK(id=1), hash TEXT NOT NULL, must_change INTEGER NOT NULL,
 cookie TEXT, issued INTEGER, seen INTEGER
);
CREATE TABLE IF NOT EXISTS bans(uid INTEGER PRIMARY KEY REFERENCES users(id));
CREATE TABLE IF NOT EXISTS disabled_games(game TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS resets (
 uid INTEGER UNIQUE NOT NULL REFERENCES users(id), status TEXT NOT NULL, digest TEXT,
 expires INTEGER, failures INTEGER DEFAULT 0, requested TEXT DEFAULT CURRENT_TIMESTAMP,
 request_id INTEGER PRIMARY KEY AUTOINCREMENT
);
CREATE TABLE IF NOT EXISTS admin_log (
 id INTEGER PRIMARY KEY, at TEXT DEFAULT CURRENT_TIMESTAMP,
 ip TEXT NOT NULL, action TEXT NOT NULL, target TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS packages(
 id TEXT NOT NULL, version TEXT NOT NULL, meta TEXT NOT NULL, binary TEXT NOT NULL,
 client TEXT NOT NULL, builtin INTEGER NOT NULL, active INTEGER DEFAULT 0,
 tested INTEGER DEFAULT 0, deleted INTEGER DEFAULT 0,
 PRIMARY KEY(id,version));
CREATE UNIQUE INDEX IF NOT EXISTS active_package ON packages(id) WHERE active=1;
CREATE TABLE IF NOT EXISTS room_versions(room_id INTEGER PRIMARY KEY, game TEXT NOT NULL, version TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS match_history(instance INTEGER PRIMARY KEY, room INTEGER, game TEXT, title TEXT,
 version TEXT, members TEXT, summary TEXT, ended TEXT DEFAULT CURRENT_TIMESTAMP);

CREATE TABLE IF NOT EXISTS room_bots(
 room_id INTEGER NOT NULL REFERENCES rooms(room_id) ON DELETE CASCADE,
 seat INTEGER NOT NULL CHECK(seat>=0), PRIMARY KEY(room_id,seat));
CREATE VIEW IF NOT EXISTS occupied_seats AS
 SELECT rp.room_id,u.id AS uid,u.nickname,rp.seat FROM room_players rp JOIN users u ON u.id=rp.uid
 UNION ALL SELECT room_id,-seat-1,'机器人 '||(seat+1),seat FROM room_bots;
CREATE TRIGGER IF NOT EXISTS clear_bots AFTER UPDATE OF status ON rooms
 WHEN NEW.status='Destroyed' BEGIN DELETE FROM room_bots WHERE room_id=NEW.room_id; END;
