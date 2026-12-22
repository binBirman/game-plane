"use strict";
let state = {};
const post = (type, data) => parent.postMessage({type,data},"*");
const gameWs = {readyState:1,send:raw=>post("action",JSON.parse(raw).data),close:()=>{}};
let myUid, boardState, gameOverNavTimer;
    const $ = (sel, el = document) => el.querySelector(sel);
    const $$ = (sel, el = document) => Array.from(el.querySelectorAll(sel));
    const el = (tag, attrs = {}, children = []) => {
        const e = document.createElement(tag);
        for (const [k, v] of Object.entries(attrs)) {
            if (k === "class") e.className = v;
            else if (k === "html") e.innerHTML = v;
            else if (k.startsWith("on") && typeof v === "function") e.addEventListener(k.slice(2), v);
            else if (typeof v === "boolean") {
                // Boolean HTML attributes (disabled / checked / required / etc.):
                // present means on, absent means off. setAttribute(name, "false") is still ON.
                if (v) e.setAttribute(k, "");
                else e.removeAttribute(k);
            } else {
                e.setAttribute(k, v);
            }
        }
        for (const c of [].concat(children)) {
            if (c == null) continue;
            e.appendChild(typeof c === "string" ? document.createTextNode(c) : c);
        }
        return e;
    };
    function toast(msg, kind = "") {
        const t = $("#toast");
        t.textContent = msg;
        t.className = "toast show " + kind;
        setTimeout(() => { t.className = "toast " + kind; }, 2500);
    }

    function renderTictactoeStage(instanceId) {
        const board = el("div", { class: "board hidden", id: "board" }, []);
        for (let i = 0; i < 9; i++) {
            const cell = el("div", { class: "cell", "data-i": String(i) });
            cell.addEventListener("click", () => onCellClick(i, cell));
            board.appendChild(cell);
        }
        const app = $("#app");
        app.appendChild(board);

        const log = el("div", { class: "event-log", id: "game-log", style: "margin-top:16px" }, "");
        app.appendChild(el("details", {}, [el("summary", {}, "对局日志"), log]));


    }

    function renderBoard() {
        if (!boardState) return;
        const cells = $$("#board .cell");
        const board = boardState.board || [];
        for (let i = 0; i < 9; i++) {
            const v = board[i];
            const c = cells[i];
            c.textContent = v && v !== 0 ? seatMark(v) : "";
            c.className = "cell";
            if (v === myUid) c.classList.add("x");
            else if (v && v !== 0) c.classList.add("o");
            if (boardState.phase !== "playing" || boardState.turn !== myUid || v) c.classList.add("disabled");
        }
        const status = $("#game-status");
        if (boardState.phase === "playing") {
            status.textContent = boardState.turn === myUid ? "轮到你" : `等待 uid=${boardState.turn} 操作`;
        }
    }

    function showGameOver(state) {
        const modal = $("#game-over-modal");
        if (!modal) return;
        const title = $("#game-over-title");
        const detail = $("#game-over-detail");
        const finalBoard = $("#game-over-final");
        const againBtn = $("#game-over-again");
        const seatLabel = (uid) => {
            const idx = (state.players || []).indexOf(uid);
            return idx === 0 ? "X" : (idx === 1 ? "O" : `uid=${uid}`);
        };
        if (state.winner) {
            const iWon = state.winner === myUid;
            title.textContent = iWon ? "胜利！" : "失败";
            title.className = iWon ? "win" : "lose";
            const winnerSeat = seatLabel(state.winner);
            detail.textContent = iWon
                ? `${winnerSeat}（你）获胜`
                : `${winnerSeat} 获胜`;
        } else {
            title.textContent = "平局";
            title.className = "draw";
            detail.textContent = "棋盘已满，势均力敌";
        }
        // Final board snapshot.
        finalBoard.innerHTML = "";
        const board = state.board || [];
        for (let i = 0; i < board.length; i++) {
            const v = board[i];
            const cell = el("div", { class: "cell" }, "");
            if (v && v !== 0) {
                cell.textContent = seatLabel(v);
                cell.classList.add(v === myUid ? "x" : "o");
            }
            finalBoard.appendChild(cell);
        }
        // "再来一局" button is only meaningful for the host of the current
        // room. We need currentRoomId (set by renderRoom) and host_uid (from
        // roomCache). The host is identified by uid match, not by the WS.
        const roomId = state.currentRoomId;
        const cached = roomId ? state.roomCache.get(roomId) : null;
        const isHost = !!(cached && cached.host_uid === myUid);
        if (againBtn) {
            againBtn.classList.toggle("hidden", !(isHost && roomId));
            againBtn.disabled = false;
        }
        modal.classList.remove("hidden");
        // Stop accepting further moves on the underlying board.
        try { gameWs && gameWs.close(); } catch {}

        // Auto-navigate to #room/<id> after a few seconds if the user does
        // not interact. The room stays alive (multi-game design) so the user
        // lands on the room page, ready for the next round.
        if (roomId && !gameOverNavTimer) {
            gameOverNavTimer = setTimeout(() => {
                if (document.body.isConnected) {
                    post("back");
                }
                gameOverNavTimer = null;
            }, 5000);
        }
    }

    function hideGameOver() {
        const modal = $("#game-over-modal");
        if (modal) modal.classList.add("hidden");
        if (gameOverNavTimer) { clearTimeout(gameOverNavTimer); gameOverNavTimer = null; }
    }

    function seatMark(uid) {
        // For tictactoe: seat 0 = X, seat 1 = O.
        // We use plain Latin letters + CSS coloring (see .cell.x / .cell.o),
        // NOT emoji ✕ / ○ — see docs/frontend-design.md §3.
        if (!boardState || !boardState.players) return "?";
        const idx = boardState.players.indexOf(uid);
        return idx === 0 ? "X" : "O";
    }

    function onCellClick(i, cellEl) {
        if (!boardState || boardState.phase !== "playing") return;
        if (boardState.turn !== myUid) { toast("不是你的回合", "error"); return; }
        if (boardState.board[i]) return;
        if (!gameWs || gameWs.readyState !== 1) return;
        gameWs.send(JSON.stringify({ type: "game", data: { action: "move", cell: i } }));
        cellEl.classList.add("disabled");
    }
    function gameLog(line) {
        const log = $("#game-log");
        if (!log) return;
        const ts = new Date().toLocaleTimeString();
        // Append one small div per entry instead of growing a giant text node.
        const entry = el("div", { class: "log-entry" }, `[${ts}] ${line}`);
        log.appendChild(entry);
        // Cap the log so the DOM doesn't grow unbounded across a long game.
        while (log.children.length > 300) {
            log.removeChild(log.firstChild);
        }
        log.scrollTop = log.scrollHeight;
    }


window.addEventListener("message", ({source,data:m})=>{
    if(source!==parent || !m) return;
    if(m.type==="init" && !myUid) {
        myUid=m.uid;
        state={uid:m.uid,currentRoomId:m.room.room_id,roomCache:new Map([[m.room.room_id,m.room]])};
        $("#game-over-back").onclick=()=>post("back");
        $("#game-over-again").onclick=()=>post("again");
        renderTictactoeStage(m.instance);
        return;
    }
    if(m.type!=="message") return;
    const msg=m.data;
    gameLog(JSON.stringify(msg));
    if(msg.type==="error" || msg.type==="game_error") return toast(msg.message,"error");
    if(msg.type==="disconnect") {
        $("#game-status").textContent = boardState?.phase === "finished" ? "本局已结束" : "连接已断开";
        return;
    }
    if(msg.type!=="snapshot" && !msg.data?.state) return;
    boardState=msg.state||msg.data.state;
    $("#board").classList.remove("hidden");
    renderBoard();
    if(boardState.phase==="finished") showGameOver(boardState);
    else $("#game-status").textContent=boardState.turn===myUid?"轮到你落子":boardState.turn<0?"机器人思考中…":"等待对方落子";
});
post("ready");
