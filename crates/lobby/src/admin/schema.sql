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

-- One row per pair, preserving the direction of pending requests.
CREATE TABLE IF NOT EXISTS friendships(
 sender INTEGER NOT NULL REFERENCES users(id), recipient INTEGER NOT NULL REFERENCES users(id),
 accepted INTEGER NOT NULL DEFAULT 0, CHECK(sender<>recipient));
CREATE UNIQUE INDEX IF NOT EXISTS friendship_pair ON friendships(min(sender,recipient),max(sender,recipient));
CREATE VIEW IF NOT EXISTS friends AS
 SELECT sender AS uid,recipient AS peer FROM friendships WHERE accepted=1
 UNION ALL SELECT recipient,sender FROM friendships WHERE accepted=1;
CREATE VIEW IF NOT EXISTS room_access AS
 SELECT room_id,uid FROM room_players
 UNION ALL SELECT r.room_id,f.peer FROM rooms r JOIN friends f ON r.host_uid=f.uid WHERE r.friends_only;
CREATE TABLE IF NOT EXISTS presence(uid INTEGER PRIMARY KEY REFERENCES users(id), seen INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS invitations(
 room_id INTEGER NOT NULL REFERENCES rooms(room_id), sender INTEGER NOT NULL, recipient INTEGER NOT NULL,
 expires INTEGER NOT NULL, PRIMARY KEY(room_id,recipient));
CREATE VIEW IF NOT EXISTS open_rooms AS
 SELECT r.room_id,r.host_uid,r.friends_only,p.meta->>'name' AS title,
 (SELECT count(*) FROM occupied_seats s WHERE s.room_id=r.room_id) AS occupied,
 p.meta->>'max_players' AS capacity
 FROM rooms r JOIN room_versions v USING(room_id) JOIN packages p ON p.id=v.game AND p.version=v.version
 WHERE r.status='Waiting' AND occupied<capacity;

CREATE TRIGGER IF NOT EXISTS invite_room_changed AFTER UPDATE OF status,host_uid ON rooms
 WHEN NEW.status<>'Waiting' OR NEW.host_uid<>OLD.host_uid BEGIN
 DELETE FROM invitations WHERE room_id=NEW.room_id; END;
CREATE TRIGGER IF NOT EXISTS invite_join AFTER INSERT ON room_players BEGIN
 DELETE FROM invitations WHERE room_id=NEW.room_id AND
 (recipient=NEW.uid OR NOT EXISTS(SELECT 1 FROM open_rooms WHERE room_id=NEW.room_id)); END;
CREATE TRIGGER IF NOT EXISTS invite_bot AFTER INSERT ON room_bots BEGIN
 DELETE FROM invitations WHERE room_id=NEW.room_id AND NOT EXISTS(SELECT 1 FROM open_rooms WHERE room_id=NEW.room_id); END;
CREATE TRIGGER IF NOT EXISTS invite_unfriend AFTER DELETE ON friendships BEGIN
 DELETE FROM invitations WHERE (sender=OLD.sender AND recipient=OLD.recipient)
 OR (sender=OLD.recipient AND recipient=OLD.sender); END;
