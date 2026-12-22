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

    let cardSelectedIndex = -1;   // index in own hand selected for play_card
    let prevRenderedPhase = null; // last phase seen by renderCardBoard — used to
                                  // detect transitions into "play" so we can
                                  // clear the selection on a new round only.
    // Card-game UI state (TYP)
    let pendingPredictRank = undefined;  // 1..5 selected before confirm, null = 跳过, undefined = 未选
    let pendingPosteriorRanks = {};       // uid → 1..5 in-progress posterior assignment
    let typSnapshot = null;              // last snapshot for re-rendering from event handlers
    let shownRounds = new Set();          // round numbers already shown a summary banner for

    let pendingGameOver = false;          // set when the 5th round ends; showGameOverForCard
                                          // fires after the user closes the round-5 summary
    // (round, uid) pairs whose first-time-commit "flash" highlight has already
    // been applied. The flash highlights the row in the posterior theme
    // yellow for 3 seconds so the user actually notices the rank changing
    // from "—" / "(待编辑)" to "第 N 名" / "未预测".
    let shownPosteriorFlash = new Set();

    function renderCardGameStage(instanceId) {
        const app = $("#app");
        const stage = el("div", { class: "card-stage", id: "card-stage" });
        stage.appendChild(el("div", { class: "seat-tl",     id: "seat-tl" }));
        stage.appendChild(el("div", { class: "seat-tr",     id: "seat-tr" }));
        stage.appendChild(el("div", { class: "seat-l",      id: "seat-l" }));
        stage.appendChild(el("div", { class: "center-area", id: "center-area" }));
        stage.appendChild(el("div", { class: "seat-r",      id: "seat-r" }));
        stage.appendChild(el("div", { class: "seat-b",      id: "seat-b" }));
        app.appendChild(stage);
        app.appendChild(el("div", { class: "card-actions", id: "card-actions" }, ""));
        app.appendChild(el("div", { class: "hand", id: "card-hand" }, ""));
        app.appendChild(el("details", {}, [el("summary", {}, "对局日志"),
            el("div", {class:"event-log", id:"game-log"})]));

        // Reset ALL per-game state before the new instance's first snapshot
        // arrives. Without this, a second TYP in the same room inherits
        // stale values from the first: shownRounds
        // would dedupe-skip the new round-0 summary, boardState / typSnapshot
        // could still carry the previous game's pending_events, the
        // 1-second countdown timer could keep ticking on stale data, and
        // the game-over modal could still be sitting on top blocking the
        // new round result popup.
        boardState = null;
        typSnapshot = null;
        cardSelectedIndex = -1;
        prevRenderedPhase = null;
        pendingPredictRank = undefined;
        pendingPosteriorRanks = {};
        shownRounds = new Set();
        shownPosteriorFlash = new Set();
        pendingGameOver = false;
        if (typCountdownTimer) {
            clearInterval(typCountdownTimer);
            typCountdownTimer = null;
        }
        typSnapshotAt = Date.now();
        if (gameOverNavTimer) {
            clearTimeout(gameOverNavTimer);
            gameOverNavTimer = null;
        }
        // Hide any leftover game-over modal from the previous instance.
        const prevModal = document.getElementById("game-over-modal");
        if (prevModal) prevModal.classList.add("hidden");
        // Remove any leftover round-summary banner.
        const prevBanner = document.getElementById("round-summary-banner");
        if (prevBanner) prevBanner.remove();


    }

    function renderCardBoard(s) {
        if (!s) return;
        typSnapshot = s;
        startTypCountdown(s);  // one-shot: live per-second re-render for countdowns
        const status = $("#game-status");
        const players = s.players || [];
        if (players.length === 0) return;

        const mySeatIdx = players.indexOf(myUid);
        if (mySeatIdx < 0) {
            // Not a player of this game (e.g. logged in as a different account,
            // or session/uid mismatch on reconnect). Tell the user instead of
            // leaving the status stuck on "已登录，等待快照".
            if (status) {
                status.textContent = `你(uid=${myUid})不在本局玩家列表 ${JSON.stringify(players)} 中`;
                status.className = "subtitle status-bar error";
            }
            return;
        }

        if (s.phase === "prior_prediction") {
            const myEntry = (s.predictions || []).find(([u]) => u === myUid);
            const myCommitted = myEntry && myEntry[1] !== null && myEntry[2];
            if (myCommitted) {
                pendingPredictRank = myEntry[1];
            } else if (s.current_player !== myUid) {
                pendingPredictRank = undefined;
            }
        } else if (s.phase === "posterior_prediction") {
            if (s.start_player !== myUid) pendingPosteriorRanks = {};
        } else if (s.phase === "play") {
            pendingPosteriorRanks = {};
            // Only reset the card selection when entering "play" from a
            // different phase (i.e. a new round). Do NOT reset on every
            // render — that path is hit on every snapshot AND every 1s
            // countdown tick AND inside the card click handler, and would
            // wipe the player's selection before they can press Confirm.
            if (prevRenderedPhase && prevRenderedPhase !== "play") {
                cardSelectedIndex = -1;
            }
        } else if (s.phase === "ended" || s.is_over) {
            pendingPosteriorRanks = {};
            pendingPredictRank = undefined;
            cardSelectedIndex = -1;
        }

        // Seat placement around the table. Self is always at the bottom.
        // Going counter-clockwise (the prediction order) from self: bottom → left
        // → top-left → top-right → right. So seat index decreases counter-clockwise.
        const positions = ["seat-b", "seat-l", "seat-tl", "seat-tr", "seat-r"];
        for (const id of positions) {
            const el_ = $("#" + id);
            if (el_) el_.innerHTML = "";
        }
        for (let phys = 0; phys < 5; phys++) {
            const seatIdx = (mySeatIdx - phys + 5) % 5;
            const uid = players[seatIdx];
            const container = $("#" + positions[phys]);
            if (!container) continue;
            // Tag the seat with the player uid so the per-second countdown
            // updater (updateTimeDisplays) can find the right time block
            // without rebuilding the entire board.
            container.dataset.uid = String(uid);
            container.appendChild(buildSeatPanel(s, seatIdx, uid, phys === 0));
        }

        renderCenterArea(s);
        renderOwnHand(s);
        renderActionPanel(s);
        prevRenderedPhase = s.phase;

        if (status) {
            if (s.phase === "waiting_all") {
                const joined = (s.online || []).length;
                const total = (s.players || []).length;
                status.textContent = `等待全部玩家连接（${joined}/${total}）`;
                status.className = "subtitle status-bar connected";
            } else if (s.is_over || s.phase === "ended") {
                status.textContent = "游戏结束";
                status.className = "subtitle status-bar";
            } else if (s.phase === "prior_prediction") {
                status.textContent = s.current_player === myUid
                    ? "轮到你：选择名次后点确认"
                    : `等待 ${getNickname(s.current_player)} 选择预测`;
                status.className = "subtitle status-bar connected";
            } else if (s.phase === "play") {
                const pending = (s.committed || []).filter(([_, c]) => c !== null).length;
                status.textContent = `出牌阶段（同时进行）— ${pending}/5 已提交`;
                status.className = "subtitle status-bar connected";
            } else if (s.phase === "posterior_prediction") {
                status.textContent = s.start_player === myUid
                    ? "你是首位玩家：编辑各玩家排名后点确认（或跳过）"
                    : `等待首位玩家 ${getNickname(s.start_player)} 提交后验预测`;
                status.className = "subtitle status-bar connected";
            }
        }

        if (s.is_over || s.phase === "ended") {
            // Defer the game-over screen until the round-5 summary closes.
            // Spec: "last round: show round summary first, then the game-over
            // page after the user dismisses the summary." For earlier rounds
            // this branch is never reached (phase never reaches "ended" until
            // round 5 finishes), so the flag is only ever set once.
            pendingGameOver = true;
        }

        // RoundResult survives the phase change. Never replay earlier rounds on reconnect.
        const result = (s.pending_events || []).find(ev => ev.kind === "RoundResult" && ev.round === s.round - 1);
        if (result && !shownRounds.has(result.round)) {
            shownRounds.add(result.round);
            const socket = gameWs;
            if (result.posterior_prediction.length) {
                showPosteriorReveal(result.posterior_prediction);
                setTimeout(() => {
                    if (gameWs === socket && typSnapshot?.round === s.round && document.body.isConnected)
                        showRoundSummary(result);
                }, 3000);
            } else showRoundSummary(result);
        }
    }

    // Live countdown: track the last snapshot's wall-clock time so we can
    // decay each player's A+B locally every second without waiting for the
    // next snapshot (which only arrives on actions or timeouts).
    let typCountdownTimer = null;
    let typSnapshotAt = Date.now();
    function startTypCountdown(s) {
        // Reset the decay baseline only when a fresh server snapshot arrives
        // (this function is called from renderCardBoard). The per-second tick
        // must NOT reset it — otherwise `Date.now() - typSnapshotAt` is always
        // ~0 ms when buildTimeEl runs, so the time displays never tick down.
        typSnapshotAt = Date.now();
        if (!s.times?.length || typCountdownTimer) return;
        typCountdownTimer = setInterval(() => {
            if (!typSnapshot) return;
            if (typSnapshot.phase === "ended" || typSnapshot.phase === "waiting_all") {
                clearInterval(typCountdownTimer);
                typCountdownTimer = null;
                return;
            }
            // Only refresh the time display in each seat panel. The previous
            // implementation called the full renderCardBoard here, which
            // (a) wiped the player's in-progress card selection, and
            // (b) rebuilt every DOM element on every tick, causing flicker.
            // It also made per-client countdown visibly drift because each
            // client ran the re-render on its own local snapshot.
            updateTimeDisplays(typSnapshot);
        }, 1000);
    }

    // Refresh only the .seat-time blocks in each seat container. Seats are
    // looked up by data-uid (set in renderCardBoard) so we don't need to
    // recompute seat indices.
    function updateTimeDisplays(s) {
        const positions = ["seat-b", "seat-l", "seat-tl", "seat-tr", "seat-r"];
        for (const id of positions) {
            const seatEl = $("#" + id);
            if (!seatEl) continue;
            const uidAttr = seatEl.dataset.uid;
            if (!uidAttr) continue;
            const uid = parseInt(uidAttr, 10);
            if (Number.isNaN(uid)) continue;
            const oldTime = seatEl.querySelector(".seat-time");
            if (!oldTime) continue;
            const newTime = buildTimeEl(s, uid);
            if (newTime) oldTime.replaceWith(newTime);
        }
    }

    // Time display: A (refresh, white) + B (reserve, orange). Zero pools are
    // hidden and the '+' sign goes away. If both are present, '+' is orange.
    //
    // The snapshot gives each player `time_a_ms`, `time_b_ms` (the FULL pools,
    // before any current thinking deduction) and `remaining_ms` (the actual
    // remaining time at the moment of the snapshot, with the ongoing thinking
    // interval already deducted by the server). The previous implementation
    // applied `decayMs` to every player's remaining time uniformly — a player
    // watching the table would see their own clock tick down while another
    // player is deliberating, which is wrong: their clock is paused.
    //
    // The server's `start_thinking` only sets `thinking_since` for the
    // player(s) actually expected to act this step:
    //   - PriorPrediction: only `current_player`
    //   - Play: every player who hasn't yet committed a card (so a player
    //     who has already played should NOT see their clock keep ticking)
    //   - PosteriorPrediction: only `start_player`
    // So the client's `decayMs` (time since the snapshot arrived locally)
    // should only be subtracted for the active thinker(s). For everyone
    // else, the clock is paused at the snapshot's frozen value.
    //
    // Correct A/B split (A drains first, then B): from
    //   totalElapsed = aMs + bMs - remaining
    //   A_rem = max(0, aMs - totalElapsed)
    //   B_rem = max(0, remaining - A_rem)
    function buildTimeEl(s, uid) {
        const t = (s.times || []).find(([u]) => u === uid);
        if (!t) return el("div", {class:"seat-time"}, "不限时");
        let [, aFull, bFull, remInit] = t;
        const inPhase = s.phase === "prior_prediction" || s.phase === "play" || s.phase === "posterior_prediction";
        let aRem, bRem;
        if (inPhase) {
            let isActiveThinker;
            if (s.phase === "prior_prediction") {
                isActiveThinker = s.current_player === uid;
            } else if (s.phase === "play") {
                // All five players decide their card simultaneously — but
                // once a player has committed their card, the backend's
                // settle_action deducts elapsed and refills A, and their
                // thinking clock is effectively paused. Use `s.committed`
                // (per-player `(uid, card | null)`) to decide: a player
                // whose entry is `null` is still deciding; a player whose
                // entry is `Some(card)` has already locked in their move.
                const committedEntry = (s.committed || []).find(([u]) => u === uid);
                const hasCommitted = !!(committedEntry && committedEntry[1] != null);
                isActiveThinker = !hasCommitted;
            } else {
                // posterior_prediction
                isActiveThinker = s.start_player === uid;
            }
            const decayMs = isActiveThinker ? Math.max(0, Date.now() - typSnapshotAt) : 0;
            const remaining = Math.max(0, remInit - decayMs);
            const totalElapsed = (aFull + bFull) - remaining;
            aRem = Math.max(0, aFull - totalElapsed);
            bRem = Math.max(0, remaining - aRem);
        } else {
            aRem = aFull;
            bRem = bFull;
        }
        const aSecs = Math.ceil(aRem / 1000);
        const bSecs = Math.ceil(bRem / 1000);
        const wrap = el("div", { class: "seat-time" });
        if (aSecs > 0) {
            wrap.appendChild(el("span", { class: "time-a" }, `${aSecs}s`));
        }
        if (aSecs > 0 && bSecs > 0) {
            wrap.appendChild(el("span", { class: "time-plus" }, " + "));
        }
        if (bSecs > 0) {
            wrap.appendChild(el("span", { class: "time-b" }, `${bSecs}s`));
        }
        if (wrap.children.length === 0) {
            wrap.appendChild(el("span", { class: "time-a" }, "0s"));
        }
        return wrap;
    }

    function buildSeatPanel(s, seatIdx, uid, isSelf) {
        const data = readPlayerData(s, uid);
        const nickname = getNickname(uid) || `uid=${uid}`;
        const avatarChar = (nickname || "?").trim().charAt(0).toUpperCase() || "?";
        const avatarColor = colorFromUid(uid);

        const panel = el("div", { class: "seat-panel" + (isSelf ? " is-self" : "") });
        if (s.start_player === uid) panel.classList.add("is-first-player");
        if (s.current_player === uid) panel.classList.add("is-active");
        // Offline if `s.online` exists and doesn't include this uid.
        if (Array.isArray(s.online) && !s.online.includes(uid)) {
            panel.classList.add("is-offline");
        }

        const header = el("div", { class: "seat-panel-header" });
        header.appendChild(el("div", { class: "avatar", style: `background: ${avatarColor}` }, avatarChar));
        const info = el("div", { class: "seat-info" });
        info.appendChild(el("div", { class: "seat-name" }, nickname));
        info.appendChild(el("div", { class: "seat-score" }, `${data.score} 分`));
        header.appendChild(info);
        panel.appendChild(header);

        // Player time: refresh pool (white) + reserve pool (orange).
        // e.g. "30s + 60s"; hides a zero pool and its '+' sign.
        // Only show for the local player — other players' remaining time
        // is just noise here (the viewer can only act on their own clock).
        if (isSelf) {
            const timeEl = buildTimeEl(s, uid);
            if (timeEl) panel.appendChild(timeEl);
        }

        const preds = el("div", { class: "seat-predictions" });
        const priorText = data.predictionCommitted
            ? (data.prediction !== null && data.prediction !== undefined
                ? `第 ${data.prediction} 名`
                : "放弃")
            : "—";
        const priorCls = data.predictionCommitted ? "committed" : "";
        preds.appendChild(el("div", { class: "prior " + priorCls }, [
            el("span", { class: "label" }, "先验"),
            priorText,
        ]));
        // Posterior: rank is determined by the FIRST player's committed list
        // (it covers all 5 players). For every other player the snapshot's
        // `posterior` field is null — we have to look up the first player's
        // entry and find the index of `uid` in their list. Skip shows "未预测"
        // for everyone. Format mirrors the prior ("第 N 名") so the seat
        // panel reads like a single column; the .committed class picks up
        // the posterior yellow theme color.
        //
        // Find the committed entry by the `committed` flag, not by matching
        // `s.start_player` — the action handler transitions to the next
        // round before broadcasting, so the snapshot's `s.start_player` is
        // the NEXT round's start_player (committed=null), not the one who
        // just committed.
        const postEntry = (s.posterior || []).find(([, , committed]) => committed);
        const startCommitted = !!postEntry;
        const committedList = postEntry ? postEntry[1] : null;
        const postText = (() => {
            if (startCommitted) {
                if (!Array.isArray(committedList) || committedList.length === 0) return "未预测";
                const idx = committedList.indexOf(uid);
                return idx >= 0 ? `第 ${idx + 1} 名` : "—";
            }
            if (s.phase === "posterior_prediction" && s.start_player === uid) return "(待编辑)";
            return "—";
        })();
        const postCls = startCommitted ? "committed" : "";
        // 3-second highlight when the seat panel first shows the committed
        // rank. The first snapshot for a given (round, uid) gets the
        // `flash` class; subsequent snapshots don't. CSS animates the
        // background pulse and removes the highlight after 3 s.
        let flashCls = "";
        if (startCommitted) {
            const flashKey = s.round + ":" + uid;
            if (!shownPosteriorFlash.has(flashKey)) {
                shownPosteriorFlash.add(flashKey);
                flashCls = "flash";
            }
        }
        preds.appendChild(el("div", { class: "posterior " + postCls + (flashCls ? " " + flashCls : "") }, [
            el("span", { class: "label" }, "后验"),
            postText,
        ]));
        panel.appendChild(preds);

        // Posterior prediction rank input — shown on EVERY player's panel during
        // the posterior phase. Only the first player can edit; others read-only.
        if (s.phase === "posterior_prediction") {
            panel.appendChild(buildPosteriorRankRow(s, uid));
        }

        // The card this player played this round — displayed next to their
        // own role card. Owner sees face-up; others see face-down.
        if (s.phase === "play" && data.committed !== null && data.committed !== undefined) {
            const slot = el("div", { class: "committed-slot" });
            if (data.committed.hidden === false) {
                slot.appendChild(window.cardRender.renderCardEl({
                    s: data.committed.s, r: data.committed.r,
                }));
            } else {
                slot.appendChild(window.cardRender.renderCardEl(null, { faceDown: true }));
            }
            panel.appendChild(slot);
        }

        if (data.history && data.history.length > 0) {
            const hist = el("div", { class: "seat-history" });
            hist.appendChild(el("span", { class: "label" }, "已出:"));
            data.history.forEach(c => hist.appendChild(window.cardRender.renderCardInlineEl(c)));
            panel.appendChild(hist);
        }

        return panel;
    }

    function readPlayerData(s, uid) {
        const predEntry = (s.predictions || []).find(([u]) => u === uid);
        const commitEntry = (s.committed || []).find(([u]) => u === uid);
        const postEntry = (s.posterior || []).find(([u]) => u === uid);
        const scoreEntry = (s.scores || []).find(([u]) => u === uid);
        const histEntry = (s.history || []).find(([u]) => u === uid);
        return {
            prediction: predEntry ? predEntry[1] : null,
            predictionCommitted: !!(predEntry && predEntry[2]),
            committed: commitEntry ? commitEntry[1] : null,
            posterior: postEntry ? postEntry[1] : null,
            posteriorCommitted: !!(postEntry && postEntry[1] !== undefined && postEntry[2]),
            score: scoreEntry ? scoreEntry[1] : 0,
            history: histEntry ? histEntry[1] : [],
        };
    }

    function buildPosteriorRankRow(s, forUid) {
        // Free-rank assignment UI: a 5x5 grid where the row is the player
        // and the columns are ranks 1..5. Clicking a cell pins that player
        // to that rank; clicking the same cell again unpins. Any other
        // player's pin for the same rank is replaced (the system enforces
        // "no duplicates" by construction here; the backend re-validates).
        //
        // State lives server-side as a dict `{ uid: rank }` in
        // `s.posterior_draft`. The first player can pick any rank for any
        // player in any order — there's no "fill in order" constraint any
        // more.
        const isEditor = s.start_player === myUid;
        const row = el("div", { class: "posterior-row" });
        // Defensive: backend may send a stale list (older binary) or a fresh
        // dict. Coerce to dict for the rendering code below.
        const draft = coercePosteriorDraft(s.posterior_draft);
        const myRank = draft[forUid] || 0;
        for (let r = 1; r <= 5; r++) {
            const btn = el("button", { class: "rank-mini" }, String(r));
            if (myRank === r) btn.classList.add("assigned");
            if (!isEditor) {
                btn.disabled = true;
                btn.title = "";
                row.appendChild(btn);
                continue;
            }
            // Disable rank r if it's already pinned to ANOTHER player. The
            // player who currently holds rank r can still click it (toggle
            // off). Disabled-state tooltip explains why.
            const occupiedByOther = Object.entries(draft).some(([u, rank]) =>
                Number(u) !== forUid && Number(rank) === r);
            btn.disabled = occupiedByOther;
            if (btn.disabled) {
                btn.title = `第 ${r} 名已被其他玩家占用`;
            }
            btn.addEventListener("click", () => {
                if (btn.disabled) return;
                const next = { ...draft };
                if (myRank === r) {
                    delete next[forUid];
                } else {
                    next[forUid] = r;
                }
                sendCardAction({ action: "draft_posterior", assignments: next });
            });
            row.appendChild(btn);
        }
        return row;
    }

    // Normalise whatever shape `s.posterior_draft` arrived in (a dict from
    // the current backend, or — during a binary skew / rollout — a stale
    // flat array from an older build) into `{ uid: rank }`.
    function coercePosteriorDraft(raw) {
        const out = {};
        if (raw && typeof raw === "object" && !Array.isArray(raw)) {
            for (const [k, v] of Object.entries(raw)) {
                const uid = parseInt(k, 10);
                const r = Number(v);
                if (!Number.isNaN(uid) && !Number.isNaN(r) && r >= 1) out[uid] = r;
            }
        } else if (Array.isArray(raw)) {
            raw.forEach((uid, idx) => {
                const u = parseInt(uid, 10);
                if (!Number.isNaN(u)) out[u] = idx + 1;
            });
        }
        return out;
    }

    function draftToMap(draft) {
        const m = {};
        draft.forEach((uid, idx) => { m[uid] = idx + 1; });
        return m;
    }

    function renderCenterArea(s) {
        const center = $("#center-area");
        if (!center) return;
        center.innerHTML = "";
        const players = s.players || [];
        const mySeatIdx = players.indexOf(myUid);
        if (mySeatIdx < 0) return;

        // 5 slots: one per seat, positioned relative to my seat.
        //   rel 0 = bottom, 1 = right, 2 = top-right, 3 = top-left, 4 = left
        const tbl = el("div", { class: "center-table" });

        if (s.phase === "play" || s.phase === "posterior_prediction") {
            // Cards stay face-down on the table during BOTH the play phase and
            // the posterior phase (reveal happens only when the round scores).
            // The owner sees their own card face-up so they can confirm what
            // they played; everyone else sees face-down.
            const committedMap = new Map(s.committed || []);
            for (let i = 0; i < players.length; i++) {
                const uid = players[i];
                // rel must mirror the seat-panel direction (counter-clockwise
                // from self in `players[]` order): the player one seat to the
                // left of self in the panel must have their card on the bottom-
                // left of the table (data-pos=1), not the bottom-right (data-
                // pos=4). The previous `(i - mySeatIdx + 5) % 5` went the
                // opposite way and put every non-self card on the wrong side.
                const rel = (mySeatIdx - i + 5) % 5;
                const committed = committedMap.get(uid);
                let card;
                if (committed && committed.hidden === false) {
                    // Own card: face-up
                    card = window.cardRender.renderCardEl({ s: committed.s, r: committed.r });
                } else if (committed) {
                    // Others' cards, or own card before fix: face-down
                    card = window.cardRender.renderCardEl(null, { faceDown: true });
                } else {
                    card = window.cardRender.renderCardEl(null);
                }
                tbl.appendChild(el("div", { class: "center-slot", "data-pos": String(rel) }, [
                    card,
                    el("div", { class: "slot-name" },
                        uid === myUid ? "你" : (getNickname(uid) || `P${i}`)),
                ]));
            }
        } else if (s.phase === "ended" || s.is_over) {
            // Revealed cards (round already scored at End).
            // `table` is now keyed by uid (per backend change).
            const tableMap = new Map(s.table || []);
            for (let i = 0; i < players.length; i++) {
                const uid = players[i];
                // Same direction as the seat panels and the play-phase slot
                // loop above — see comment there.
                const rel = (mySeatIdx - i + 5) % 5;
                const cardData = tableMap.get(uid);
                const card = cardData
                    ? window.cardRender.renderCardEl({ s: cardData.s, r: cardData.r })
                    : window.cardRender.renderCardEl(null);
                tbl.appendChild(el("div", { class: "center-slot", "data-pos": String(rel) }, [
                    card,
                    el("div", { class: "slot-name" },
                        uid === myUid ? "你" : (getNickname(uid) || `P${i}`)),
                ]));
            }
        }

        center.appendChild(tbl);
    }

    function renderOwnHand(s) {
        const handEl = $("#card-hand");
        if (!handEl) return;
        handEl.innerHTML = "";
        if (!s.hand) return;
        const canPlay = s.phase === "play" && !s.is_over && !s.committed.some(([uid,c])=>uid===myUid && c);
        s.hand.forEach((c, idx) => {
            // Clicking selects the card (no immediate send); a confirm button in
            // the action panel then submits play_card. Selected card is raised.
            const card = window.cardRender.renderCardEl({ s: c.s, r: c.r }, {
                clickable: canPlay,
                selected: cardSelectedIndex === idx,
                onClick: () => {
                    if (cardSelectedIndex === idx) cardSelectedIndex = -1;
                    else cardSelectedIndex = idx;
                    // Re-render only the hand + action panel — the full
                    // renderCardBoard would rebuild every seat panel, which
                    // (a) is expensive, (b) destroys DOM nodes that may be in
                    // the middle of being interacted with, and (c) re-enters
                    // the play-phase branch that resets selection state.
                    renderOwnHand(typSnapshot);
                    renderActionPanel(typSnapshot);
                },
            });
            handEl.appendChild(card);
        });
    }

    function renderActionPanel(s) {
        const actionsEl = $("#card-actions");
        if (!actionsEl) return;
        actionsEl.innerHTML = "";

        if (s.is_over || s.phase === "ended") {
            actionsEl.appendChild(el("span", { class: "subtitle" }, "本局已结束，返回房间后可由房主重新开局。"));
            return;
        }
        if (s.phase === "prior_prediction") {
            if (s.current_player === myUid) {
                actionsEl.appendChild(buildPredictPanel(s));
            } else {
                actionsEl.appendChild(el("div", { class: "subtitle" },
                    `等待 ${getNickname(s.current_player)} 预测中…`));
            }
            return;
        }
        if (s.phase === "play") {
            const committed = (s.committed || []).filter(([_, c]) => c !== null).length;
            const group = el("div", { class: "group" }, [
                el("span", { class: "subtitle" },
                    `出牌阶段 — ${committed}/5 已提交`),
            ]);
            if (!s.committed.some(([uid,c])=>uid===myUid && c)) {
                // Confirm button: enabled once a hand card is selected.
                const sel = cardSelectedIndex >= 0 ? cardSelectedIndex : null;
                const confirm = el("button", { class: "primary confirm", disabled: sel === null },
                    sel === null ? "先点选一张手牌" : `确认出第 ${sel + 1} 张`);
                confirm.addEventListener("click", () => {
                    if (cardSelectedIndex < 0) return;
                    sendCardAction({ action: "play_card", card_index: cardSelectedIndex });
                    cardSelectedIndex = -1;
                });
                group.appendChild(confirm);
            }
            actionsEl.appendChild(group);
            return;
        }
        if (s.phase === "posterior_prediction") {
            if (s.start_player === myUid) {
                actionsEl.appendChild(buildPosteriorActions(s));
            } else {
                actionsEl.appendChild(el("div", { class: "subtitle" },
                    `等待首位玩家 ${getNickname(s.start_player)} 提交后验预测`));
            }
        }
    }

    function buildPredictPanel(s) {
        const group = el("div", { class: "group" }, [el("label", {}, "选择名次：")]);
        const myEntry = (s.predictions || []).find(([u]) => u === myUid);
        // has_predicted (entry[2]) is the authoritative "已提交" flag — a skipped
        // player has prediction=null but has_predicted=true.
        const myCommitted = myEntry && myEntry[2];

        if (myCommitted) {
            group.appendChild(el("span", { style: "color:var(--ok);font-weight:700" },
                myEntry[1] !== null
                    ? `已预测第 ${myEntry[1]} 名（不可更改）`
                    : "已放弃预测（不可更改）"));
            return group;
        }

        for (let r = 1; r <= 5; r++) {
            const btn = el("button", { class: "rank-pick" + (pendingPredictRank === r ? " selected" : "") }, String(r));
            btn.addEventListener("click", () => {
                pendingPredictRank = r;
                renderActionPanel(typSnapshot);
            });
            group.appendChild(btn);
        }
        const skipBtn = el("button", {
            class: "rank-pick skip" + (pendingPredictRank === null ? " selected" : ""),
        }, "放弃");
        // 放弃 = 选择"不预测"作为输入，仍需点确认提交。
        skipBtn.addEventListener("click", () => {
            pendingPredictRank = null;
            renderActionPanel(typSnapshot);
        });
        group.appendChild(skipBtn);

        const confirm = el("button", { class: "primary confirm" }, "确认");
        confirm.disabled = (pendingPredictRank === undefined);
        confirm.addEventListener("click", () => {
            if (pendingPredictRank === undefined) return;
            sendCardAction({ action: "predict", rank: pendingPredictRank });
        });
        group.appendChild(confirm);

        return group;
    }

    function buildPosteriorActions(s) {
        const group = el("div", { class: "group" }, [el("label", {}, "后验预测：")]);

        const myEntry = (s.posterior || []).find(([u]) => u === myUid);
        const myCommitted = myEntry && myEntry[1] !== undefined && myEntry[2];
        if (myCommitted) {
            group.appendChild(el("span", { style: "color:var(--warn);font-weight:700" }, "已提交"));
            return group;
        }

        // "Upload" is enabled only when every player is pinned to a distinct
        // rank (5 unique ranks covering all 5 players). The dict→list
        // conversion happens at click time, not on every keystroke, so the
        // UI doesn't churn while the first player is still picking.
        const draft = coercePosteriorDraft(s.posterior_draft);
        const players = s.players || [];
        const allPinned = players.length > 0 && players.every(uid => draft[uid] != null);
        const ranksUsed = Object.values(draft);
        const allUnique = new Set(ranksUsed).size === ranksUsed.length;
        const ready = allPinned && allUnique && ranksUsed.length === players.length;

        const confirm = el("button", { class: "primary confirm" }, "上传");
        confirm.disabled = !ready;
        confirm.title = ready ? "" : "需要给所有玩家各分配一个不重复的名次";
        confirm.addEventListener("click", () => {
            if (!ready) return;
            // Convert the dict to a best→worst list (rank 1 first, rank n last)
            // for the wire — the backend still validates the list strictly.
            const list = [];
            for (let r = 1; r <= players.length; r++) {
                const uid = Object.entries(draft).find(([_, rank]) => Number(rank) === r)?.[0];
                if (uid) list.push(parseInt(uid, 10));
            }
            sendCardAction({ action: "posterior_predict", rank_list: list });
        });
        group.appendChild(confirm);

        const skip = el("button", {}, "跳过");
        skip.addEventListener("click", () => {
            sendCardAction({ action: "posterior_predict", rank_list: [] });
        });
        group.appendChild(skip);

        return group;
    }

    // Pop a centered 3-second overlay listing the first player's committed
    // posterior prediction (best → worst). Triggered from renderCardBoard on
    // the transition into "posterior_prediction committed" within a round.
    function showPosteriorReveal(rankList) {
        const overlay = el("div", { class: "posterior-reveal-overlay" }, [
            el("div", { class: "posterior-reveal" }, [
                el("div", { class: "posterior-reveal-title" }, "后验预测"),
                el("ol", { class: "posterior-reveal-list" },
                    rankList.map((uid, idx) =>
                        el("li", { class: "posterior-reveal-item" }, [
                            el("span", { class: "rank-num" }, String(idx + 1)),
                            el("span", { class: "rank-name" }, getNickname(uid) || `uid=${uid}`),
                        ])
                    )
                ),
                el("div", { class: "posterior-reveal-hint" }, "3 秒后自动关闭"),
            ]),
        ]);
        document.body.appendChild(overlay);
        setTimeout(() => overlay.remove(), 3000);
    }

    function sendCardAction(actionObj) {
        if (!gameWs || gameWs.readyState !== 1) return;
        gameWs.send(JSON.stringify({ type: "game", data: actionObj }));
    }

    function getNickname(uid) {
        const rid = state.currentRoomId;
        // 管理员试运行使用房间号 0。
        if (rid == null) return null;
        const room = state.roomCache.get(rid);
        if (!room) return null;
        const p = (room.players || []).find(pp => pp.uid === uid);
        return p ? p.nickname : null;
    }

    function colorFromUid(uid) {
        const h = ((uid * 137) % 360 + 360) % 360;
        return `hsl(${h}, 55%, 45%)`;
    }

    function showRoundSummary(ev) {
        // Centered, text-based round result with a per-player score breakdown.
        const prev = document.getElementById("round-summary-banner");
        if (prev) prev.remove();
        const wrap = el("div", { class: "round-summary", id: "round-summary-banner" });
        wrap.appendChild(el("div", { class: "round-summary-title" }, `第 ${(ev.round || 0) + 1} 轮结算`));

        // Header row (columns).
        const head = el("div", { class: "rs-row rs-head" }, [
            el("span", { class: "rs-rank" }, "名次"),
            el("span", { class: "rs-name" }, "玩家"),
            el("span", { class: "rs-card" }, "出牌"),
            el("span", { class: "rs-num" }, "排序分"),
            el("span", { class: "rs-num" }, "先验分"),
            el("span", { class: "rs-num" }, "后验分"),
            el("span", { class: "rs-num" }, "本轮总"),
        ]);
        wrap.appendChild(head);

        const score_delta = ev.score_delta || [];
        const rank_score = ev.rank_score || [];
        const prediction_score = ev.prediction_score || [];
        const posterior_score = ev.posterior_score || [];
        // Map uid → its row index in score_* arrays (aligned by seat, not by rank).
        // score arrays are indexed by seat; ranking is ordered best→worst.
        const playersOrder = (typSnapshot && typSnapshot.players) || [];
        const seatOfUid = new Map(playersOrder.map((uid, i) => [uid, i]));

        (ev.ranking || []).forEach((uid, i) => {
            const seat = seatOfUid.get(uid);
            const safe = (arr, dflt) => seat != null && seat < arr.length ? arr[seat] : dflt;
            const rs = safe(rank_score, 0);
            const ps = safe(prediction_score, 0);
            const pos = safe(posterior_score, 0);
            const total = safe(score_delta, rs + ps + pos);

            // cards are [suit, rank] integer pairs aligned with ranking.
            const cardPair = (ev.cards || [])[i];
            const cardText = cardPair
                ? window.cardRender.renderCardInline({ s: cardPair[0], r: cardPair[1] })
                : "?";
            const cardColor = cardPair ? (cardPair[0] === 1 || cardPair[0] === 2 ? "red" : "blue") : "red";
            const row = el("div", { class: "rs-row" + (uid === myUid ? " rs-me" : "") }, [
                el("span", { class: "rs-rank" }, String(i + 1)),
                el("span", { class: "rs-name" }, uid === myUid ? "你" : (getNickname(uid) || `uid=${uid}`)),
                el("span", { class: "rs-card rs-card-" + cardColor }, cardText),
                el("span", { class: "rs-num" }, fmtDelta(rs)),
                el("span", { class: "rs-num" }, fmtDelta(ps)),
                el("span", { class: "rs-num" }, fmtDelta(pos)),
                el("span", { class: "rs-num rs-total" }, fmtDelta(total)),
            ]);
            wrap.appendChild(row);
        });

        // Close button — dismiss the modal manually (otherwise auto-closes in 15s).
        // If this is the round-5 summary (game over pending), reveal the final
        // scores AFTER the user has had a chance to read the round result.
        const finishIfPending = () => {
            if (!wrap.isConnected) return;
            wrap.remove();
            if (pendingGameOver && ev.round === 4) {
                pendingGameOver = false;
                if (typSnapshot) showGameOverForCard(typSnapshot);
            }
        };
        const close = el("button", { class: "rs-close" }, "关闭");
        close.addEventListener("click", finishIfPending);
        wrap.appendChild(close);

        document.body.appendChild(wrap);
        // Longer display, centered; user can close earlier with the button.
        setTimeout(finishIfPending, 15000);
    }

    function fmtDelta(v) {
        if (v === 0) return "0";
        return (v > 0 ? "+" : "") + v;
    }

    function showGameOverForCard(s) {
        const modal = $("#game-over-modal");
        if (!modal) return;
        if (!modal.classList.contains("hidden")) return;
        const title = $("#game-over-title");
        const detail = $("#game-over-detail");
        const finalBoard = $("#game-over-final");
        if (title) title.textContent = "游戏结束";
        if (detail) {
            const final = s.pending_events && s.pending_events.find(e => e.kind === "GameEnded");
            const scores = (final && final.final_scores) || (s.scores || []);
            const ranked = scores.slice().sort((a, b) => b[1] - a[1]);
            const me = ranked.find(([u]) => u === myUid);
            if (me) {
                const myRank = ranked.indexOf(me) + 1;
                detail.textContent = `你的最终名次：第 ${myRank} / ${ranked.length}（${me[1]} 分）`;
            } else {
                detail.textContent = "";
            }
        }
        if (finalBoard) {
            finalBoard.innerHTML = "";
            // Use a vertical ranked list (one row per player, sorted by
            // score high→low). The .cell class is shared with tictactoe's
            // 3×3 grid; the .final-rank-* classes below only apply to TYP
            // and lay things out as a single column.
            finalBoard.classList.add("final-rank-list");
            const final = s.pending_events && s.pending_events.find(e => e.kind === "GameEnded");
            const scores = (final && final.final_scores) || (s.scores || []);
            const ranked = scores
                .slice()
                .sort((a, b) => b[1] - a[1]);
            if (ranked.length === 0) {
                // Fallback: derive from s.players / s.scores if no GameEnded
                // event arrived (e.g. lobby restarted the snapshot).
                (s.players || []).forEach(uid => {
                    const sc = (s.scores || []).find(([u]) => u === uid);
                    ranked.push([uid, sc ? sc[1] : 0]);
                });
                ranked.sort((a, b) => b[1] - a[1]);
            }
            ranked.forEach(([uid, score], idx) => {
                const isMe = uid === myUid;
                const row = el("div",
                    { class: "cell final-rank-row" + (isMe ? " final-rank-me" : "") },
                    [
                        el("span", { class: "final-rank-num" }, String(idx + 1)),
                        el("span", { class: "final-rank-name" }, isMe ? "你" : (getNickname(uid) || `uid=${uid}`)),
                        el("span", { class: "final-rank-score" }, `${score} 分`),
                    ]);
                finalBoard.appendChild(row);
            });
        }
        $("#game-over-again")?.classList.add("hidden");
        modal.classList.remove("hidden");
        const roomId = state.currentRoomId;
        if (roomId && !gameOverNavTimer) {
            gameOverNavTimer = setTimeout(() => {
                if (document.body.isConnected) post("back");
                gameOverNavTimer = null;
            }, 5000);
        }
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
        renderCardGameStage(m.instance);
        return;
    }
    if(m.type!=="message") return;
    const msg=m.data;
    gameLog(JSON.stringify(msg));
    if(msg.type==="error" || msg.type==="game_error") return toast(msg.message,"error");
    if(msg.type==="disconnect") {
        $("#game-status").textContent = boardState?.phase === "ended" || boardState?.is_over ? "本局已结束" : "连接已断开";
        return;
    }
    if(msg.type!=="snapshot" && !msg.data?.state) return;
    boardState=msg.state||msg.data.state;
    renderCardBoard(boardState);
});
post("ready");
