(function () {
    "use strict";

    // ─── state ────────────────────────────────────────────────────────
    // Persist a small slice of state to localStorage so that after a page
    // refresh (state is otherwise reinitialised to zero) we can still render
    // the room correctly — without this, getNickname returns null and every
    // seat panel falls back to "uid=N". Specifically we persist:
    //   - currentRoomId: the room the user is currently inside
    //   - roomCache:     the cached RoomInfo for that room (has player
    //                    uids and nicknames, which getNickname looks up)
    function loadRoomCacheFromStorage() {
        try {
            const obj = JSON.parse(localStorage.getItem("lobby_room_cache") || "{}");
            // JSON.stringify serialises Map keys as strings, so a key like
            // number 5 becomes "5" in storage. The rest of the code looks
            // up with the number (e.g. `state.roomCache.get(roomId)`) — a
            // string key would make every lookup miss and force every
            // getNickname() to fall back to "uid=N". Re-parse to numbers.
            const m = new Map();
            for (const [k, v] of Object.entries(obj)) {
                const n = parseInt(k, 10);
                if (!Number.isNaN(n)) m.set(n, v);
            }
            return m;
        } catch { return new Map(); }
    }
    function saveRoomCacheToStorage() {
        const obj = {};
        for (const [k, v] of state.roomCache) obj[k] = v;
        try { localStorage.setItem("lobby_room_cache", JSON.stringify(obj)); } catch {}
    }

    const state = {
        token: localStorage.getItem("lobby_token") || "",
        uid: parseInt(localStorage.getItem("lobby_uid") || "0", 10),
        nickname: localStorage.getItem("lobby_nick") || "",
        ws: null,
        wsInstance: 0,
        wsLog: [],
        roomCache: loadRoomCacheFromStorage(),
        lastRoomPlayerUids: new Set(),
        roomPollTimer: null,
        roomPollRoomId: 0,
        roomLastFetchAt: 0,
        knownGames: new Map(),
        // The room_id of the page the user is currently inside. Tracked so
        // the game-over modal can route back to #room/<id> (not #lobby).
        // Persisted so a refresh on #game/<id> still has a valid room to
        // look up nicknames against.
        currentRoomId: parseInt(localStorage.getItem("lobby_current_room_id") || "0", 10),
    };

    function gameMeta(type){return state.knownGames.get(type)||{name:type,icon:"generic"};}
    // ─── helpers ──────────────────────────────────────────────────────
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

    function prettyJSON(t) { try { return JSON.stringify(JSON.parse(t), null, 2); } catch { return t; } }

    function escapeHtml(s) {
        return String(s).replace(/[&<>"']/g, (c) => ({
            "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;"
        })[c]);
    }

    function toast(msg, kind = "") {
        const t = $("#toast");
        t.textContent = msg;
        t.className = "toast show " + kind;
        setTimeout(() => { t.className = "toast " + kind; }, 2500);
    }

    async function logout() {
        // Best-effort server-side session revoke. Failures (offline, 401,
        // already-revoked) are silently swallowed — the local clear below
        // is what actually un-authenticates the UI.
        try {
            await fetch("/api/logout", { method: "POST", headers: { "Authorization": "Bearer " + state.token } });
        } catch (_) { /* network error etc. — keep going */ }
        localStorage.removeItem("lobby_token");
        localStorage.removeItem("lobby_uid");
        localStorage.removeItem("lobby_nick");
        state.token = state.uid = 0; state.nickname = "";
        stopRoomPolling();
        location.hash = "#login";
        render();
    }

    function responseError(status, text) {
        let error;
        try { error = JSON.parse(text).error; } catch {}
        if (error?.code === "ROOM_NOT_FOUND") return new Error("房间不存在或已关闭");
        return new Error(status+" "+(error?.message || text));
    }

    async function api(path, body) {
        const headers = { "Content-Type": "application/json" };
        if (state.token) headers["Authorization"] = "Bearer " + state.token;
        const res = await fetch(path, {
            method: "POST",
            headers,
            body: JSON.stringify(body || {}),
        });
        const text = await res.text();
        if (!res.ok) throw responseError(res.status, text);
        return JSON.parse(text);
    }

    async function apiGet(path) {
        const headers = {};
        if (state.token) headers["Authorization"] = "Bearer " + state.token;
        const res = await fetch(path, { headers });
        const text = await res.text();
        if (!res.ok) throw responseError(res.status, text);
        return JSON.parse(text);
    }

    // ─── captcha ──────────────────────────────────────────────────────
    async function solveCaptcha() {
        const res = await fetch("/api/captcha/challenge", { method: "POST" });
        if (!res.ok) throw new Error("captcha fetch failed");
        const { challenge, difficulty } = await res.json();
        const enc = new TextEncoder();
        const digest = await pickSha256();
        let nonce = 0;
        while (true) {
            const input = enc.encode(challenge + ":" + nonce);
            const hash = await digest(input);
            if (leadingZeros(hash) >= difficulty) return { challenge, nonce: String(nonce) };
            nonce++;
        }
    }

    function leadingZeros(hash) {
        let bits = 0;
        for (const b of hash) {
            if (b === 0) bits += 8;
            else { bits += Math.clz32(b) - 24; break; }
        }
        return bits;
    }

    // WebCrypto.subtle is only available in a Secure Context (HTTPS or
    // localhost/127.0.0.1). When the page is served over plain HTTP from a
    // remote address we fall back to a pure-JS SHA-256 so the PoW solver
    // still works (slower, but functional).
    function pickSha256() {
        if (typeof crypto !== "undefined" && crypto.subtle && typeof crypto.subtle.digest === "function") {
            return (input) => crypto.subtle.digest("SHA-256", input).then((buf) => new Uint8Array(buf));
        }
        return (input) => Promise.resolve(jsSha256(input));
    }

    // Minimal SHA-256 (pure JS). Returns Uint8Array(32).
    function jsSha256(bytes) {
        function rotr(n, x) { return (x >>> n) | (x << (32 - n)); }
        const K = [
            0x428a2f98,0x71374491,0xb5c0fbcf,0xe9b5dba5,0x3956c25b,0x59f111f1,0x923f82a4,0xab1c5ed5,
            0xd807aa98,0x12835b01,0x243185be,0x550c7dc3,0x72be5d74,0x80deb1fe,0x9bdc06a7,0xc19bf174,
            0xe49b69c1,0xefbe4786,0x0fc19dc6,0x240ca1cc,0x2de92c6f,0x4a7484aa,0x5cb0a9dc,0x76f988da,
            0x983e5152,0xa831c66d,0xb00327c8,0xbf597fc7,0xc6e00bf3,0xd5a79147,0x06ca6351,0x14292967,
            0x27b70a85,0x2e1b2138,0x4d2c6dfc,0x53380d13,0x650a7354,0x766a0abb,0x81c2c92e,0x92722c85,
            0xa2bfe8a1,0xa81a664b,0xc24b8b70,0xc76c51a3,0xd192e819,0xd6990624,0xf40e3585,0x106aa070,
            0x19a4c116,0x1e376c08,0x2748774c,0x34b0bcb5,0x391c0cb3,0x4ed8aa4a,0x5b9cca4f,0x682e6ff3,
            0x748f82ee,0x78a5636f,0x84c87814,0x8cc70208,0x90befffa,0xa4506ceb,0xbef9a3f7,0xc67178f2,
        ];
        let l = bytes.length;
        const withLen = (l + 9 + 63) & ~0x3f;
        const buf = new Uint8Array(withLen);
        buf.set(bytes);
        buf[l] = 0x80;
        const bitLen = l * 8;
        const dv = new DataView(buf.buffer);
        dv.setUint32(withLen - 4, bitLen >>> 0, false);
        dv.setUint32(withLen - 8, Math.floor(bitLen / 0x100000000), false);

        const H = [
            0x6a09e667,0xbb67ae85,0x3c6ef372,0xa54ff53a,
            0x510e527f,0x9b05688c,0x1f83d9ab,0x5be0cd19,
        ];
        const W = new Uint32Array(64);
        for (let off = 0; off < withLen; off += 64) {
            for (let i = 0; i < 16; i++) W[i] = dv.getUint32(off + i * 4, false);
            for (let i = 16; i < 64; i++) {
                const s0 = rotr(7, W[i-15]) ^ rotr(18, W[i-15]) ^ (W[i-15] >>> 3);
                const s1 = rotr(17, W[i-2]) ^ rotr(19, W[i-2]) ^ (W[i-2] >>> 10);
                W[i] = (W[i-16] + s0 + W[i-7] + s1) | 0;
            }
            let [a,b,c,d,e,f,g,h] = H;
            for (let i = 0; i < 64; i++) {
                const S1 = rotr(6, e) ^ rotr(11, e) ^ rotr(25, e);
                const ch = (e & f) ^ (~e & g);
                const t1 = (h + S1 + ch + K[i] + W[i]) | 0;
                const S0 = rotr(2, a) ^ rotr(13, a) ^ rotr(22, a);
                const mj = (a & b) ^ (a & c) ^ (b & c);
                const t2 = (S0 + mj) | 0;
                h = g; g = f; f = e; e = (d + t1) | 0;
                d = c; c = b; b = a; a = (t1 + t2) | 0;
            }
            H[0] = (H[0] + a) | 0; H[1] = (H[1] + b) | 0;
            H[2] = (H[2] + c) | 0; H[3] = (H[3] + d) | 0;
            H[4] = (H[4] + e) | 0; H[5] = (H[5] + f) | 0;
            H[6] = (H[6] + g) | 0; H[7] = (H[7] + h) | 0;
        }
        const out = new Uint8Array(32);
        const odv = new DataView(out.buffer);
        for (let i = 0; i < 8; i++) odv.setUint32(i * 4, H[i], false);
        return out;
    }

    // ─── auth pages ───────────────────────────────────────────────────
    function renderAuth() {
        $("#topbar").classList.add("hidden");
        const app = $("#app");
        app.innerHTML = "";
        const cover=el("section",{class:"cover"},el("h1",{},"Game Plane"));
        const tabs = el("nav", { class: "tabs" }, [
            el("button", { id: "tab-login", class: "active", onclick: () => showTab("login") }, "登录"),
            el("button", { id: "tab-register", onclick: () => showTab("register") }, "注册"),
        ]);


        const loginForm = el("form", { class: "card", id: "form-login", novalidate: true, onsubmit: handleLogin }, [
            fieldGroup("用户名", el("input", { name: "username", required: true, autocomplete: "username" })),
            fieldGroup("密码", passwordInput("password", "current-password")),
            el("button", { class: "primary", type: "submit" }, "登录"),
        ]);
        const registerForm = el("form", { class: "card hidden", id: "form-register", novalidate: true, onsubmit: handleRegister }, [
            fieldGroup("用户名", el("input", { name: "username", required: true, autocomplete: "username" }), "3-20 字符"),
            fieldGroup("密码", passwordInput("password", "new-password"), "至少 8 位"),
            fieldGroup("确认密码", passwordInput("password_confirm", "new-password"), "再次输入密码，必须一致"),
            fieldGroup("昵称", el("input", { name: "nickname", required: true })),
            el("button", { class: "primary", type: "submit" }, "创建账号"),
        ]);
        loginForm.append(el("button",{type:"button",onclick:()=>passwordDialog("request")},"忘记密码"),
            el("button",{type:"button",onclick:()=>passwordDialog("confirm")},"已有重置码"));
        app.appendChild(el("div", {class:"auth-shell"}, [
            cover, el("section", {class:"auth-pane"}, [tabs, loginForm, registerForm])
        ]));
    }

    function passwordDialog(mode) {
        const dialog = el("dialog", { class: "account-dialog" });
        const form = el("form", { class: "card" });
        const title = {request:"申请密码重置",confirm:"使用重置码",change:"修改密码"};
        form.append(el("h2", {}, title[mode]));
        if (mode !== "change") form.append(fieldGroup("用户名", el("input", {name:"username", required:true})));
        if (mode === "confirm") form.append(fieldGroup("重置码", el("input", {name:"code", required:true, autocomplete:"off"})));
        if (mode === "change") form.append(fieldGroup("原密码", passwordInput("current","current-password")));
        if (mode !== "request") {
            form.append(fieldGroup("新密码", passwordInput("password","new-password"),"至少 8 位"));
            form.append(fieldGroup("确认密码", passwordInput("confirm","new-password")));
        }
        const message = el("p", {role:"status"}, mode==="request"?"提交后请联系管理员核实身份，获取一次性重置码。":"修改成功后所有设备需要重新登录。");
        const submit = el("button",{type:"submit",class:"primary"},"提交");
        form.append(message, submit, el("button",{type:"button",onclick:()=>dialog.close()},"关闭"));
        form.onsubmit = async e=>{
            e.preventDefault();
            submit.disabled=true;
            try {
                const paths={request:"/api/password/requests",confirm:"/api/password/confirm",change:"/api/account/password"};
                await api(paths[mode],Object.fromEntries(new FormData(form)));
                form.reset();
                message.textContent=mode==="request"?"如账号存在，请联系管理员获取重置码。":"密码已更新，请重新登录。";
                if(mode==="change") await logout();
            } catch(err) {message.textContent=err.message;submit.disabled=false}
        };
        dialog.append(form);
        dialog.onclose=()=>dialog.remove();
        document.body.append(dialog);
        dialog.showModal();
    }

    function fieldGroup(label, inputOrWrap, hint) {
        // The wrapped password field is a `<div class="pwd-wrap">`; pull
        // the inner input so error binding still works.
        const input = inputOrWrap.matches?.("input")
            ? inputOrWrap
            : inputOrWrap.querySelector("input");
        const id = input?.getAttribute("name") || "";
        const errorSlot = el("div", { class: "field-error", "data-error-for": id, role: "alert" });
        const wrap = el("label", { class: "field-group" }, [
            label,
            inputOrWrap,
            hint ? el("div", { class: "field-hint" }, hint) : null,
            errorSlot,
        ]);
        // Mark invalid + clear as user types.
        if (input) input.addEventListener("input", () => {
            input.classList.remove("invalid");
            errorSlot.textContent = "";
        });
        return wrap;
    }

    // Password input wrapped with a show/hide toggle button. Toggle swaps
    // `type` between "password" and "text" and updates the label. Plain text
    // (no emoji — see docs/frontend-design.md §5) so the affordance reads
    // the same on every OS.
    function passwordInput(name, autocomplete) {
        const input = el("input", { name, type: "password", required: true, autocomplete });
        const btn = el("button", {
            type: "button",
            class: "pwd-toggle",
            "aria-label": "显示密码",
            "aria-pressed": "false",
            onclick: () => {
                const show = input.type === "password";
                input.type = show ? "text" : "password";
                btn.textContent = show ? "隐藏" : "显示";
                btn.setAttribute("aria-label", show ? "隐藏密码" : "显示密码");
                btn.setAttribute("aria-pressed", show ? "true" : "false");
            },
        }, "显示");
        return el("div", { class: "pwd-wrap" }, [input, btn]);
    }

    function setFieldError(form, name, message) {
        const input = form.querySelector(`[name="${name}"]`);
        if (!input) return;
        input.classList.add("invalid");
        const slot = form.querySelector(`[data-error-for="${name}"]`);
        if (slot) slot.textContent = message;
    }

    function clearFieldErrors(form) {
        form.querySelectorAll(".field-error").forEach(s => s.textContent = "");
        form.querySelectorAll("input.invalid").forEach(i => i.classList.remove("invalid"));
    }

    function showTab(name) {
        $$("#app .tabs button").forEach(b => b.classList.toggle("active", b.id === "tab-" + name));
        $("#form-login").classList.toggle("hidden", name !== "login");
        $("#form-register").classList.toggle("hidden", name !== "register");
    }

    function clientValidate(form) {
        clearFieldErrors(form);
        const fd = new FormData(form);
        const username = (fd.get("username") || "").trim();
        const password = fd.get("password") || "";
        let ok = true;
        if (form.id === "form-register") {
            if (username.length < 3 || username.length > 20) {
                setFieldError(form, "username", "用户名需 3-20 字符");
                ok = false;
            }
            if (password.length < 8) {
                setFieldError(form, "password", "密码至少 8 位");
                ok = false;
            }
            const passwordConfirm = fd.get("password_confirm") || "";
            if (password !== passwordConfirm) {
                setFieldError(form, "password_confirm", "两次输入的密码不一致");
                ok = false;
            }
            const nickname = (fd.get("nickname") || "").trim();
            if (!nickname) {
                setFieldError(form, "nickname", "请填写昵称");
                ok = false;
            }
        } else {
            if (!username) { setFieldError(form, "username", "请填写用户名"); ok = false; }
            if (!password) { setFieldError(form, "password", "请填写密码"); ok = false; }
        }
        return ok;
    }

    // Map a backend error code to the field it should be shown against.
    function mapBackendErrorToField(form, errMessage) {
        // errMessage looks like "400 WEAK_PASSWORD: ...".
        const m = errMessage.match(/^[0-9]+\s+(\w+):\s*(.*)$/);
        const code = m ? m[1] : "";
        const detail = m ? m[2] : errMessage;
        if (code === "USERNAME_TAKEN" || code === "USER_NOT_FOUND" || code === "INVALID_CREDENTIALS") {
            setFieldError(form, "username", detail);
            return true;
        }
        if (code === "WEAK_PASSWORD" || code === "INVALID_CREDENTIALS") {
            setFieldError(form, "password", detail);
            return true;
        }
        return false;
    }

    async function handleLogin(e) {
        e.preventDefault();
        const form = e.target;
        if (!clientValidate(form)) return;
        const fd = new FormData(form);
        const btn = form.querySelector("button[type=submit]");
        if (btn) { btn.disabled = true; btn.textContent = "登录中…"; }
        try {
            toast("正在计算人机验证…", "");
            const captcha = await solveCaptcha();
            const r = await api("/api/login", { username: fd.get("username"), password: fd.get("password"), captcha });
            state.token = r.token; state.uid = r.uid;
            state.nickname = (await apiGet("/api/account/profile")).nickname;
            localStorage.setItem("lobby_token", r.token);
            localStorage.setItem("lobby_uid", String(r.uid));
            localStorage.setItem("lobby_nick", state.nickname);
            toast("登录成功", "ok");
            location.hash = "#lobby";
            render();
        } catch (err) {
            clearFieldErrors(form);
            if (!mapBackendErrorToField(form, err.message)) {
                toast(err.message, "error");
            }
            if (btn) { btn.disabled = false; btn.textContent = "登录"; }
        }
    }

    async function handleRegister(e) {
        e.preventDefault();
        const form = e.target;
        if (!clientValidate(form)) return;
        const fd = new FormData(form);
        const btn = form.querySelector("button[type=submit]");
        if (btn) { btn.disabled = true; btn.textContent = "创建中…"; }
        try {
            toast("正在计算人机验证…", "");
            const captcha = await solveCaptcha();
            const r = await api("/api/register", {
                username: fd.get("username"), password: fd.get("password"), nickname: fd.get("nickname"), captcha,
            });
            toast("注册成功", "ok");
            // Reset form and switch to login tab.
            form.reset();
            showTab("login");
        } catch (err) {
            clearFieldErrors(form);
            if (!mapBackendErrorToField(form, err.message)) {
                toast(err.message, "error");
            }
            if (btn) { btn.disabled = false; btn.textContent = "创建账号"; }
        }
    }

    // ─── lobby ────────────────────────────────────────────────────────
    const button=(title,onclick,style="ghost")=>el("button",{type:"button",class:style,onclick},title);
    const go=route=>location.hash="#"+route;
    const page=()=>$("#app");
    const fail=e=>toast(e.message,"error");
    function popup(title) {
        const card=el("div",{class:"card"},[el("h2",{},title)]);
        const dlg=el("dialog",{class:"account-dialog"},card);
        card.append(button("关闭",()=>dlg.close(),"close"));
        dlg.onclose=()=>dlg.remove();
        document.body.append(dlg);
        dlg.showModal();
        return card;
    }
    function rules(game){
        const box=popup(game.name+" · 规则");
        for(const line of (game.rules||"暂未提供规则").split("\n")){
            if(!line.trim())continue;
            const heading=/^#{1,4} /.test(line);
            box.append(el(heading?"strong":"p",{},line.replace(/^#{1,4} /,"").replace(/^- /,"• ")));
        }
    }
    async function roomRules(id){
        try{rules((await apiGet("/api/rooms/"+id+"/package")).game)}catch(e){fail(e)}
    }
    let refresh, socket;
    async function catalog(){
        const {games}=await apiGet("/api/games");
        games.sort((a,b)=>(a.order||0)-(b.order||0));
        state.knownGames=new Map(games.map(g=>[g.type,g]));
        return games;
    }
    async function renderLobby(){
        const q=el("input",{type:"search",placeholder:"搜索房间号、游戏名称或房主昵称","aria-label":"搜索房间"});
        const filter=el("select",{"aria-label":"游戏"},el("option",{value:""},"全部游戏"));
        const status=el("select",{"aria-label":"状态"},["全部状态","等待中","游戏中"].map((x,i)=>el("option",{value:["","Waiting","Running"][i]},x)));
        const list=el("div",{id:"room-list",class:"room-list"},"加载中…");
        page().replaceChildren(el("div",{class:"page-line"},[el("h1",{},"游戏大厅"),button("＋ 创建房间",()=>go("create"),"primary")]),
            el("div",{class:"filters"},[q,filter,status,button("刷新",()=>{roomsLoaded=false;load()})]),list);
        let rooms=[],busy=false,roomsLoaded=false;
        const mine=r=>r.players.some(p=>p.uid===state.uid);
        function draw(){
            if(!list.isConnected)return;
            const term=q.value.trim().toLowerCase().replace(/^#/,"");
            renderRoomList(rooms.filter(r=>(!filter.value||r.game_type===filter.value)&&(!status.value||status.value===r.status)&&
                (!term||String(r.room_id)===term||[gameMeta(r.game_type).name,r.players.find(p=>p.uid===r.host_uid)?.nickname].some(x=>x?.toLowerCase().includes(term))))
                .sort((a,b)=>Number(mine(b))-Number(mine(a))));
        }
        async function load(){
            if(busy||!list.isConnected)return;
            busy=true;
            try{
                const [games,result]=await Promise.all([roomsLoaded?Array.from(state.knownGames.values()):catalog(),apiGet("/api/rooms")]);
                roomsLoaded=true;
                const value=filter.value;
                if(filter.dataset.games!==JSON.stringify(games.map(g=>[g.type,g.name]))){
                    filter.dataset.games=JSON.stringify(games.map(g=>[g.type,g.name]));
                    filter.length=1;
                    games.forEach(g=>filter.add(new Option(g.name,g.type)));
                    filter.value=value;
                    if(filter.selectedIndex<0)filter.selectedIndex=0;
                }
                rooms=result.rooms;draw();
            }catch(e){if(list.isConnected)list.textContent=e.message}finally{busy=false}
        }
        q.oninput=filter.onchange=status.onchange=draw;
        refresh=setInterval(()=>{if(!document.hidden)load()},6000);
        await load();
    }
    let social = null, socialTimer, socialSeq = 0;
    async function syncFriends() {
        const seq = ++socialSeq;
        const data = await apiGet("/api/friends");
        if (seq !== socialSeq || !state.token) return;
        const changed = JSON.stringify(social) !== JSON.stringify(data);
        social = data;
        const count = data.requests.filter(r => r.incoming).length + data.invites.length;
        const nav = $('[data-nav="friends"]');
        nav.replaceChildren("好友");
        if (count) nav.append(el("span",{class:"friend-count"},String(count)));
        if (changed && location.hash === "#friends") drawFriends();
    }

    async function friendAction(action, uid, room_id) {
        try {
            await api("/api/friends",{action,uid,room_id});
            if (action === "invite") toast("已邀请，2 分钟内有效","ok");
            if (action === "request") toast("已发送好友申请","ok");
            await syncFriends();
            if (location.hash.startsWith("#room/")) await pollRoom(state.currentRoomId);
        } catch (e) { fail(e); }
    }

    function seatFriend(p, rid) {
        if (!social) return null;
        if (social.friends.some(f => f.uid === p.uid)) return el("small",{class:"friend-tag"},"已是好友");
        const req = social.requests.find(f => f.uid === p.uid);
        if (!req) return button("＋ 加好友",()=>friendAction("request",p.uid,rid));
        return req.incoming ? button("接受申请",()=>friendAction("accept",p.uid),"primary")
                            : button("撤销申请",()=>friendAction("cancel",p.uid));
    }

    async function joinFriend(id) {
        try {
            await api("/api/rooms/"+id+"/join",{});
            go("room/"+id);
        } catch(e) { fail(e); syncFriends().catch(fail); }
    }

    function inviteFromRoom(room) {
        const box = popup("邀请好友 · #"+room.room_id);
        const available = social.friends.filter(f=>f.status==="idle" && !room.players.some(p=>p.uid===f.uid));
        if (!available.length) box.append(el("p",{class:"muted"},"暂时没有空闲的好友"));
        for (const f of available) {
            box.append(el("div",{class:"friend-row"},[
                el("strong",{class:"friend-info"},f.nickname+" #"+f.uid),
                button("邀请",()=>{
                    box.closest("dialog").close();
                    friendAction("invite",f.uid,room.room_id);
                },"primary")
            ]));
        }
    }

    function renderFriends() {
        const input = el("input",{type:"search",inputmode:"numeric",placeholder:"输入好友 UID","aria-label":"好友 UID"});
        const result = el("div",{"aria-live":"polite"});
        const form = el("form",{class:"friend-search"},[input,el("button",{type:"submit",class:"primary"},"搜索")]);
        const lists = el("div",{id:"friend-lists"});
        let seq = 0;
        input.oninput = () => { ++seq; result.replaceChildren(); };
        form.onsubmit = async event => {
            event.preventDefault();
            const current = ++seq;
            const raw = input.value.trim(), uid = Number(raw);
            if (!/^[1-9][0-9]*$/.test(raw) || !Number.isSafeInteger(uid)) {
                result.textContent = "请输入正确的 UID";
                return;
            }
            if (uid === state.uid) { result.textContent = "这是你自己的 UID"; return; }
            result.textContent = "搜索中…";
            try {
                const [user] = await Promise.all([apiGet("/api/friends/"+uid),syncFriends()]);
                if (current !== seq) return;
                if (!user) { result.textContent = "未找到该用户"; return; }
                result.replaceChildren(el("div",{class:"friend-row"},[
                    el("strong",{class:"friend-info"},user.nickname+" #"+user.uid),
                    el("div",{id:"friend-match","data-uid":uid})
                ]));
                drawFriends();
            } catch (e) { if (current === seq) result.textContent = e.message; }
        };
        page().replaceChildren(el("div",{class:"page-line"},[
            el("h1",{},"好友"),el("span",{class:"muted"},"我的 UID · "+state.uid)
        ]),el("section",{class:"card friend-search-card"},[form,result]),lists);
        if (social) drawFriends();
        else lists.textContent = "正在加载好友…";
    }

    function drawFriends() {
        const lists = $("#friend-lists");
        if (!lists || !social) return;
        const {friends,requests,invites,rooms} = social;
        const nodes = [];
        const match = $("#friend-match");
        if (match) {
            const uid = Number(match.dataset.uid);
            const pending = requests.find(r=>r.uid===uid);
            if (friends.some(f=>f.uid===uid)) match.textContent = "已是好友";
            else if (pending) match.textContent = pending.incoming ? "对方已申请" : "已发送申请";
            else match.replaceChildren(button("＋ 添加好友",()=>friendAction("request",uid),"primary"));
        }
        function group(title,rows) {
            if (rows.length) nodes.push(el("section",{class:"card friend-group"},[el("h2",{},title),...rows]));
        }
        function row(f,detail,...actions) {
            return el("div",{class:"friend-row"},[
                el("div",{class:"friend-info"},[el("strong",{},f.nickname),el("small",{class:"muted"}," #"+f.uid),
                    el("div",{class:"muted"},detail)]),...actions]);
        }
        group("房间邀请",invites.map(i=>row(i,i.title+" · #"+i.room_id+" · "+i.count+"/"+i.max+" 人",
            button("忽略",()=>friendAction("ignore",i.uid,i.room_id)),
            button("加入房间",()=>joinFriend(i.room_id),"primary"))));
        group("收到的申请",requests.filter(r=>r.incoming).map(r=>
            row(r,"想加你为好友",button("拒绝",()=>friendAction("decline",r.uid)),button("同意",()=>friendAction("accept",r.uid),"primary"))));
        group("发出的申请",requests.filter(r=>!r.incoming).map(r=>
            row(r,"等待对方同意",button("撤销申请",()=>friendAction("cancel",r.uid)))));
        const labels = {idle:"空闲",playing:"游戏中",waiting:"等待开局",offline:"离线"};
        group("我的好友 · "+friends.length,friends.map(f=>{
            const invite = () => {
                if (rooms.length === 1) return friendAction("invite",f.uid,rooms[0].room_id);
                const box = popup("邀请到房间");
                for (const r of rooms) box.append(button(r.title+" · #"+r.room_id,()=>{
                    box.closest("dialog").close();
                    friendAction("invite",f.uid,r.room_id);
                }));
            };
            return row(f,[el("span",{class:"presence "+f.status}),labels[f.status],f.title?" · "+f.title:""],
                f.room_id ? button("加入房间",()=>joinFriend(f.room_id),"primary") : null,
                f.status==="idle" && rooms.length ? button("邀请",invite,"primary") : null,
                button("删除",()=>{if(confirm("删除好友 "+f.nickname+" 吗？"))friendAction("remove",f.uid)}));
        }));
        if (!friends.length) nodes.push(el("section",{class:"card"},"还没有好友。搜索 UID 或在房间内添加好友。"));
        lists.replaceChildren(...nodes);
    }

    async function createRoom(g,config={},dlg,friends_only=false){
        try{
            const r=await api("/api/rooms",{game_type:g.type,config,friends_only});
            dlg?.close();
            go("room/"+r.room_id);
        }catch(e){fail(e)}
    }
    function configure(g){
        if(!g.settings?.length && !social?.friends.length)return createRoom(g);
        const box=popup(g.name),config={};
        const visibility=el("select",{},[el("option",{value:"public"},"公开房间"),el("option",{value:"friends"},"好友房 · 仅房主的好友可加入")]);
        if(social?.friends.length) box.append(el("label",{},["房间类型",visibility]));
        for(const f of g.settings||[]){
            config[f.key]=f.default;
            const line=el("label",{},f.label);
            if(f.type==="radio"){
                f.options.forEach(x=>line.append(el("span",{},[el("input",{type:"radio",name:f.key,checked:x===f.default,onchange:()=>config[f.key]=x}),String(x)])));
            }else if(f.type==="select"){
                line.append(el("select",{onchange:e=>config[f.key]=f.options[e.target.selectedIndex]},f.options.map(x=>el("option",{selected:x===f.default},x==="unlimited"?"不限时":String(x)))));
            }else if(f.type==="number"){
                line.append(el("input",{type:"number",value:f.default,oninput:e=>config[f.key]=e.target.valueAsNumber}));
            }else line.append(el("input",{type:"checkbox",checked:f.default,onchange:e=>config[f.key]=e.target.checked}));
            box.append(line);
        }
        box.append(button("查看规则",()=>rules(g)),button("创建房间",()=>createRoom(g,config,box.closest("dialog"),visibility.value==="friends"),"primary"));
    }
    async function renderCreate(){
        const shelf=el("div",{class:"shelf"});
        page().replaceChildren(button("← 返回大厅",()=>go("lobby")),el("h1",{},"选择游戏"),shelf);
        const [games]=await Promise.all([catalog(),syncFriends()]);
        if(!games.length)shelf.textContent="暂时没有可用游戏";
        for(const g of games){
            const cover=button("",()=>configure(g),"poster");
            cover.setAttribute("aria-label","创建 "+g.name+" 房间");
            cover.append(g.cover?el("img",{src:g.cover,alt:g.name}):el("strong",{},g.name),
                el("span",{},[g.description||g.name,el("b",{},"创建房间 →")]));
            shelf.append(el("article",{},[cover,el("h2",{},g.name),el("small",{},(g.min_players===g.max_players?g.max_players:g.min_players+"–"+g.max_players)+" 人"+(g.estimated_minutes?" · 约 "+g.estimated_minutes+" 分钟":"")+(g.max_bots?" · 支持人机":"")),
                el("div",{class:"row"},[button("简介",()=>popup(g.name).append(el("p",{},g.description||g.name))),button("游戏规则",()=>rules(g))])]));
        }
    }
    async function renderProfile(){
        const p=await apiGet("/api/account/profile");
        if(location.hash!=="#profile")return;
        const name=el("input",{value:p.nickname,maxlength:20,"aria-label":"昵称"});
        const save=async()=>{
            await api("/api/account/profile",{nickname:name.value});
            localStorage.lobby_nick=state.nickname=name.value.trim();render();toast("昵称已更新","ok");
        };
        const history=el("section",{class:"card"},el("h2",{},"最近对局"));
        if(!p.history.length)history.append("还没有已完成的对局");
        for(const h of p.history){
            const s=h.summary||{},scores=s.scores||[],score=scores.find(x=>x[0]===p.uid)?.[1];
            const result=score!=null?"第 "+(1+scores.filter(x=>x[1]>score).length)+" 名 · "+score+" 分":
                "winner" in s?(s.winner===null?"平局":s.winner===p.uid?"胜利":"落败"):"已完成";
            const row=el("details",{},el("summary",{},new Date(h.ended.replace(" ","T")+"Z").toLocaleString()+" · "+h.title+" · #"+h.room+" · "+result));
            row.append(el("small",{},"版本 "+h.version+" · 对局 "+h.instance));
            const seat=scores.findIndex(x=>x[0]===p.uid);
            for(const e of s.events||[])if(e.kind==="RoundResult" && seat>=0){
                row.append(el("p",{},"第 "+(e.round+1)+" 轮 · 第 "+(e.ranking.indexOf(p.uid)+1)+" 名 · 排位 "+e.rank_score[seat]+" / 先验 "+e.prediction_score[seat]+" / 后验 "+e.posterior_score[seat]+" · 合计 "+e.score_delta[seat]));
            }
            if(s.board)row.append(el("pre",{},s.board.map((x,i)=>(!x?"·":x===p.uid?"我":"对")+(i%3===2?"\n":"  ")).join("")));
            history.append(row);
        }
        page().replaceChildren(el("h1",{},"个人中心"),el("section",{class:"card"},[
            el("h2",{},"基本资料"),p.username+" · UID "+p.uid+" · 注册于 "+p.created.slice(0,10),
            el("div",{class:"row"},[name,button("保存昵称",()=>save().catch(fail),"primary")]),
            el("h2",{},"账号安全"),el("div",{class:"row"},[button("修改密码",()=>passwordDialog("change")),button("退出所有设备",async()=>{
                if(confirm("退出所有设备？"))try{await api("/api/account/profile",{logout_all:true});await logout()}catch(e){fail(e)}
            })])
        ]),history);
    }
    function renderRoomList(rooms) {
        const list = $("#room-list");
        list.innerHTML = "";
        if (rooms.length === 0) {
            list.appendChild(el("div", { class: "status-bar" }, "暂无房间，创建一个吧。"));
            return;
        }
        for (const r of rooms) {
            const meta = gameMeta(r.game_type);
            const players = r.players.map(p => (p.uid===r.host_uid?"房主 ":"")+p.nickname).join(", ") || "(空)";
            const item = el("div", { class: "room-item" }, [
                el("div", { class: "info" }, [
                    el("div", {}, [
                        el("strong", {}, `#${r.room_id}`),
                        r.friends_only ? el("span",{class:"friend-tag"},"好友房") : null,
                        " ",
                        el("span", { class: "game-icon game-icon--" + (meta.icon||"generic") + " room-list-icon", "aria-hidden": "true" }),
                        " ",
                        button(meta.name,()=>roomRules(r.room_id)),
                        " ",
                        el("span", { class: "status-tag status-" + r.status }, statusLabel(r.status)),
                    ]),
                    el("div", { class: "meta" }, `玩家 ${r.players.length}/${r.max_players ?? "?"}: ${players}`),
                ]),
                r.players.some(p=>p.uid===state.uid) ? button("返回房间",()=>go("room/"+r.room_id),"primary") :
                r.status==="Waiting" && r.players.length<r.max_players ? button("加入",async()=>{
                    try{await api("/api/rooms/"+r.room_id+"/join",{});go("room/"+r.room_id)}catch(e){fail(e)}
                },"primary") : button("查看",()=>go("room/"+r.room_id)),
            ]);
            list.appendChild(item);
        }
    }

    function stopRoomPolling() {
        if (state.roomPollTimer) {
            clearInterval(state.roomPollTimer);
            state.roomPollTimer = null;
        }
        state.roomPollRoomId = 0;
    }

    function startRoomPolling(roomId) {
        stopRoomPolling();
        state.roomPollRoomId = roomId;
        state.roomPollTimer = setInterval(() => pollRoom(roomId), 2000);
    }

    async function pollRoom(roomId) {
        if (location.hash !== "#room/" + roomId) { stopRoomPolling(); return; }
        try {
            const r = await apiGet("/api/rooms/"+roomId);
            if(location.hash!=="#room/"+roomId)return;
            const prev = state.roomCache.get(roomId);
            detectPlayerChanges(prev, r);
            state.roomCache.set(roomId, r);
            saveRoomCacheToStorage();
            renderRoomDetail(r, { fromPoll: true });
            state.roomLastFetchAt = Date.now();
            const dot = $("#poll-dot");
            if (dot) dot.classList.remove("error");
        } catch (e) {
            const dot = $("#poll-dot");
            if (dot) dot.classList.add("error");
            console.warn("pollRoom failed", e);
        }
    }

    function detectPlayerChanges(prev, next) {
        if (!prev) return;
        const prevUids = new Set(prev.players.map(p => p.uid));
        const nextUids = new Set(next.players.map(p => p.uid));
        for (const p of next.players) {
            if (!prevUids.has(p.uid)) toast(`${p.nickname} 加入了`, "ok");
        }
        for (const p of prev.players) {
            if (!nextUids.has(p.uid) && p.uid !== state.uid) toast(`${p.nickname} 离开了`, "");
        }
        // host changed
        if (prev.host_uid !== next.host_uid) {
            if (next.host_uid === state.uid) toast("你现在是房主了", "ok");
        }
        // status transitions
        if (prev.status !== next.status) {
            const labels = {
                Waiting: "回到等待中",
                Starting: "游戏启动中…",
                Running: "游戏已开始",
                Finished: "本局结束",
                Destroyed: "房间已销毁",
            };
            toast(labels[next.status] || ("状态 → " + next.status), next.status === "Running" ? "ok" : "");
            // Auto-enter the game once it starts running (all players join).
            if (next.status === "Running" && next.current_instance_id) {
                const inRoom = next.players.some(p => p.uid === state.uid);
                if (inRoom) {
                    stopRoomPolling();
                    location.hash = "#game/" + next.current_instance_id;
                }
            }
        }
    }

    async function renderRoom(roomId) {
        stopRoomPolling();
        state.currentRoomId = roomId;
        localStorage.setItem("lobby_current_room_id", String(roomId));
        $("#topbar").classList.remove("hidden");
        $("#user-info").textContent = state.nickname;
        const app = $("#app");
        app.innerHTML = "";

        // Header
        const header = el("div", { class: "room-header" }, [
            el("button", { class: "ghost room-back", onclick: () => location.hash = "#lobby" }, "← 返回"),
            el("div", { class: "room-id" }, [
                el("span", { class: "muted" }, "房间"),
                " ",
                el("strong", { id: "room-id-num" }, "#" + roomId),
                " ",
                el("button", { class: "ghost icon-btn", title: "复制房间号", "aria-label": "复制房间号", onclick: () => copyRoomId(roomId) }, "复制"),
            ]),
            el("div", { class: "poll-indicator", id: "poll-dot-wrap", title: "实时同步中" }, [
                el("span", { id: "poll-dot", class: "poll-dot" }),
                el("span", { class: "muted", style: "font-size:11px" }, "live"),
            ]),
        ]);
        app.appendChild(header);

        const wrap = el("div", { id: "room-detail", class: "room-detail" });
        wrap.appendChild(renderRoomDetailSkeleton());
        app.appendChild(wrap);

        try {
            const r = await apiGet("/api/rooms/"+roomId);
            if(location.hash!=="#room/"+roomId)return;
            const pkg=await apiGet("/api/rooms/"+roomId+"/package");
            if(location.hash!=="#room/"+roomId)return;
            header.append(button("游戏规则",()=>roomRules(roomId)));
            state.knownGames.set(r.game_type,pkg.game);
            state.roomCache.set(roomId, r);
            saveRoomCacheToStorage();
            wrap.innerHTML = "";
            renderRoomDetail(r, { fromPoll: false });
            startRoomPolling(roomId);
        } catch (e) {
            wrap.innerHTML = "";
            wrap.appendChild(el("div", { class: "status-bar error" }, escapeHtml(e.message)));
        }
    }

    function renderRoomDetailSkeleton() {
        const wrap = el("div", {});
        // banner
        wrap.appendChild(el("div", { class: "room-banner" }, [
            el("div", { class: "game-icon skeleton" }),
            el("div", { class: "room-banner-text" }, [
                el("div", { class: "skeleton skel-row medium" }),
                el("div", { class: "skeleton skel-row long" }),
                el("div", { class: "skeleton skel-row long" }),
            ]),
        ]));
        // seats
        const seats = el("div", { class: "seat-grid" });
        for (let i = 0; i < 2; i++) seats.appendChild(el("div", { class: "seat skeleton skel-seat" }));
        const card = el("div", { class: "card players-card" }, [
            el("div", { class: "skeleton skel-row medium" }),
            seats,
        ]);
        wrap.appendChild(card);
        // actions
        wrap.appendChild(el("div", { class: "card room-actions" }, [
            el("div", { class: "skeleton skel-row medium" }),
            el("div", { class: "row", style: "margin-top:8px;gap:8px" }, [
                el("div", { class: "skeleton skel-button" }),
                el("div", { class: "skeleton skel-button" }),
            ]),
        ]));
        return wrap;
    }

    async function copyRoomId(roomId) {
        try {
            await navigator.clipboard.writeText(String(roomId));
            toast("房间号已复制", "ok");
        } catch (e) {
            toast("复制失败，请手动选择", "error");
        }
    }

    function renderRoomDetail(r, opts = {}) {
        const wrap = $("#room-detail");
        if (!wrap) return;
        wrap.innerHTML = "";

        const isHost = r.host_uid === state.uid;
        const playerUids = new Set(r.players.map(p => p.uid));
        const inRoom = playerUids.has(state.uid);
        const meta = gameMeta(r.game_type);
        const minP = r.min_players ?? 2;
        const maxP = r.max_players ?? 2;
        const need = Math.max(0, minP - r.players.length);

        // ── status banner ──────────────────────────────────────────
        const banner = el("div", { class: "room-banner" }, [
            meta.cover?el("img",{class:"game-icon",src:meta.cover,alt:meta.name}):el("div", { class: "game-icon game-icon--" + (meta.icon || "generic") }, [
                el("span", { class: "visually-hidden" }, meta.name || r.game_type),
            ]),
            el("div", { class: "room-banner-text" }, [
                el("div", { class: "room-banner-name" }, [
                    el("strong", {}, meta.name || r.game_type),
                    r.friends_only ? el("span",{class:"friend-tag"},"好友房") : null,
                    r.variant ? el("span", { class: "variant-tag" }, " · " + r.variant) : null,
                ]),
                el("div", { class: "room-banner-desc muted" }, meta.description || ""),
            ]),
            el("div", { class: "spacer" }),
            el("div", { class: "room-banner-status" }, [
                el("span", { class: "status-tag status-" + r.status, id: "room-status-tag" }, statusLabel(r.status)),
            ]),
        ]);
        wrap.appendChild(banner);

        // ── players ────────────────────────────────────────────────
        const playerBlock = el("div", { class: "card players-card" });
        playerBlock.appendChild(el("div", { class: "players-header" }, [
            el("strong", {}, "玩家"),
            el("span", { class: "muted" }, ` ${r.players.length} / ${maxP}`),
            need > 0 ? el("span", { class: "players-need muted" }, ` · 至少还需 ${need} 人`) : null,
        ]));

        const canManageBots=isHost && ["Waiting","Finished"].includes(r.status) && meta.max_bots>0;
        const changeBot=async(seat,add)=>{
            try{
                await api("/api/rooms/"+r.room_id+"/bots",{seat,add});
                await pollRoom(r.room_id);
            }catch(e){fail(e)}
        };
        const canAddBot=canManageBots && r.players.filter(p=>p.bot).length<meta.max_bots;
        const seats = el("div", { class: "seat-grid" });
        const taken = new Map();
        for (const p of r.players) taken.set(p.seat, p);

        for (let s = 0; s < maxP; s++) {
            const p = taken.get(s);
            if (p) {
                const isMe = p.uid === state.uid;
                const isH = p.uid === r.host_uid;
                seats.appendChild(el("div", { class: "seat seat-filled" + (isMe ? " seat-self" : "") }, [
                    el("div", { class: "seat-num" }, "座位 " + s),
                    el("div", { class: "seat-avatar" }, (p.nickname || "?").slice(0, 1).toUpperCase()),
                    el("div", { class: "seat-name" }, [
                        el("span", {}, p.nickname || "(无昵称)"),
                        isMe ? el("span", { class: "self-tag" }, "你") : null,
                        isH ? el("span", { class: "host-tag" }, "房主") : null,
                    ]),
                    inRoom && !isMe && !p.bot ? seatFriend(p,r.room_id) : null,
                    p.bot && canManageBots ? button("移除机器人",()=>changeBot(s,false)) :
                    el("div", { class: "seat-uid muted" }, p.bot?"电脑玩家":"#" + p.uid),
                ]));
            } else {
                seats.appendChild(el("div", { class: "seat seat-empty" }, [
                    el("div", { class: "seat-num" }, "座位 " + s),
                    el("div", { class: "seat-avatar seat-avatar-empty" }, "·"),
                    el("div", { class: "seat-name muted" }, "等待玩家"),
                    canAddBot?button("＋ 添加机器人",()=>changeBot(s,true)):null,
                ]));
            }
        }
        playerBlock.appendChild(seats);
        wrap.appendChild(playerBlock);

        // ── actions ────────────────────────────────────────────────
        const actions = el("div", { class: "room-actions card" });
        renderRoomActions(actions, r, { isHost, inRoom, minP, maxP });
        wrap.appendChild(actions);

        // ── instance panel (Running / Finished) ────────────────────
        if ((r.status === "Running" || r.status === "Finished") && r.current_instance_id) {
            const inst = el("div", { class: "card instance-card" }, [
                el("div", { class: "instance-header" }, [
                    el("strong", {}, statusLabel(r.status)),
                    el("span", { class: "muted" }, ` · 实例 #${r.current_instance_id}`),
                ]),
                r.status === "Running" && inRoom
                    ? el("button", { class: "primary", onclick: () => location.hash = "#game/" + r.current_instance_id }, "进入游戏")
                    : null,
            ]);
            wrap.appendChild(inst);
        }

        // ── info footer ────────────────────────────────────────────
        const footer = el("div", { class: "room-footer muted" }, [
            el("span", {}, "房主 UID: " + r.host_uid),
            " · ",
            el("span", {}, "游戏类型: " + r.game_type),
            r.timer_preset ? el("span", {}, r.timer_preset === "unlimited" ? " · 不限时" : " · 计时 " + r.timer_preset + " 秒") : null,
            r.variant ? " · " : "",
            r.variant ? el("span", {}, "variant: " + r.variant) : null,
        ]);
        wrap.appendChild(footer);

        if (!opts.fromPoll) {
            // initial: focus title
            const idEl = $("#room-id-num");
            if (idEl) idEl.textContent = "#" + r.room_id;
        }
    }

    function renderRoomActions(container, r, ctx) {
        const { isHost, inRoom, minP, maxP } = ctx;
        container.innerHTML = "";

        const banner = el("div", { class: "actions-hint muted" }, actionHint(r, ctx));
        container.appendChild(banner);

        const btns = el("div", { class: "actions-buttons" });

        // Waiting — not in room: join button
        if (r.status === "Waiting" && !inRoom) {
            const roomFull = r.players.length >= maxP;
            btns.appendChild(el("button", {
                class: "primary",
                "data-action": "join",
                disabled: roomFull,
                title: roomFull ? "房间已满" : "加入此房间",
                onclick: () => joinRoom(r.room_id),
            }, roomFull ? "房间已满" : "加入房间"));
        }

        // Waiting — in room: leave button (everyone), start button (host only)
        if (r.status === "Waiting" && inRoom) {
            if (isHost) {
                if (r.players.length < maxP && social?.friends.length)
                    btns.append(button("邀请好友",()=>inviteFromRoom(r)));
                const ready = r.players.length >= minP;
                btns.appendChild(el("button", {
                    class: "primary",
                    "data-action": "start",
                    disabled: !ready,
                    title: ready ? "开始游戏" : `需要至少 ${minP} 名玩家`,
                    onclick: () => startGame(r.room_id),
                }, ready ? "开始游戏" : `等待玩家 (${r.players.length}/${minP})`));
            }
            btns.appendChild(el("button", {
                class: "ghost danger",
                "data-action": "leave",
                title: "离开房间（点击确认）",
                onclick: (ev) => confirmThen(ev.currentTarget, "确认离开？", () => leaveRoom(r.room_id)),
            }, "离开房间"));
        }

        // Starting — non-actionable hint
        if (r.status === "Starting") {
            btns.appendChild(el("span", { class: "muted" }, "游戏启动中…"));
        }

        // Running — handled by instance panel below (button there)
        // Finished — host can replay; non-host waits
        if (r.status === "Finished") {
            if (isHost) {
                btns.appendChild(el("button", {
                    class: "primary",
                    "data-action": "start",
                    onclick: () => startGame(r.room_id),
                }, "再来一局"));
            } else {
                btns.appendChild(el("span", { class: "muted" }, "等待房主开下一局…"));
            }
            btns.appendChild(el("button", {
                class: "ghost danger",
                "data-action": "leave",
                title: "离开房间（点击确认）",
                onclick: (ev) => confirmThen(ev.currentTarget, "确认离开？", () => leaveRoom(r.room_id)),
            }, "离开房间"));
        }

        // Destroyed — only show "back" hint
        if (r.status === "Destroyed") {
            btns.appendChild(el("span", { class: "muted" }, "房间已销毁"));
        }

        container.appendChild(btns);
    }

    function actionHint(r, ctx) {
        const { isHost, inRoom, minP } = ctx;
        if (r.status === "Waiting") {
            if (!inRoom) return "空闲中，加入即可参与。";
            if (isHost) {
                if (r.players.length < minP) return `你是房主，至少需要 ${minP} 名玩家才能开始。`;
                return "所有玩家已就位，可以开局了。";
            }
            return "等待房主开局…";
        }
        if (r.status === "Starting") return "正在 spawn 游戏进程…";
        if (r.status === "Running") return "游戏进行中。";
        if (r.status === "Finished") return "本局已结束。";
        if (r.status === "Destroyed") return "房间已销毁。";
        return "";
    }

    function statusLabel(s) {
        return ({
            Waiting: "等待中",
            Starting: "启动中",
            Running: "进行中",
            Finished: "已结束",
            Destroyed: "已销毁",
        })[s] || s;
    }

    async function joinRoom(id) {
        const btn = findActionButton("join");
        if (btn) { btn.disabled = true; btn.textContent = "加入中…"; }
        try {
            const r = await api(`/api/rooms/${id}/join`, {});
            toast("已加入房间", "ok");
            state.roomCache.set(id, r);
            saveRoomCacheToStorage();
            renderRoomDetail(r, { fromPoll: false });
        } catch (e) {
            toast(e.message, "error");
            if (btn) { btn.disabled = false; btn.textContent = "加入房间"; }
        }
    }

    async function leaveRoom(id) {
        const btn = findActionButton("leave");
        if (btn) { btn.disabled = true; btn.textContent = "离开中…"; }
        try {
            await api(`/api/rooms/${id}/leave`, {});
            toast("已离开", "ok");
            stopRoomPolling();
            location.hash = "#lobby";
        } catch (e) {
            toast(e.message, "error");
            if (btn) { btn.disabled = false; btn.textContent = "离开房间"; }
        }
    }

    async function startGame(id) {
        const btn = findActionButton("start");
        if (btn) { btn.disabled = true; btn.textContent = "启动中…"; }
        try {
            // Backend returns {instance_id, ws_url}, NOT a RoomInfo — do NOT
            // pass this to renderRoomDetail (it would crash on r.players).
            const r = await api(`/api/rooms/${id}/start`, {});
            toast("游戏已启动", "ok");
            // Host jumps straight into the game. Non-hosts stay on the room
            // page and click "进入游戏" once polling shows Running.
            setTimeout(() => { location.hash = "#game/" + r.instance_id; }, 600);
        } catch (e) {
            toast(e.message, "error");
            if (btn) { btn.disabled = false; btn.textContent = "开始游戏"; }
        }
    }

    function findActionButton(name) {
        const root = document.querySelector("#room-detail");
        return root ? root.querySelector(`button[data-action="${name}"]`) : null;
    }

    // Inline two-step confirmation: first click changes label/color + arms a 5s timer.
    // Second click within the window runs the action. Otherwise reverts.
    function confirmThen(btn, prompt, action) {
        if (!btn || btn.dataset.armed === "1") {
            if (btn) { btn.dataset.armed = ""; }
            return action();
        }
        btn.dataset.armed = "1";
        const original = btn.textContent;
        btn.textContent = prompt;
        btn.classList.add("confirm");
        if (btn._confirmTimer) clearTimeout(btn._confirmTimer);
        btn._confirmTimer = setTimeout(() => {
            btn.textContent = original;
            btn.classList.remove("confirm");
            btn.dataset.armed = "";
        }, 5000);
    }

    async function renderGame(id){
        const rid=state.currentRoomId;
        const [room,pkg]=await Promise.all([apiGet("/api/rooms/"+rid),apiGet("/api/rooms/"+rid+"/package")]);
        if(location.hash!=="#game/"+id)return;
        if(!pkg.html||room.current_instance_id!==id)throw Error("当前游戏不可用，请返回房间重新进入");
        const frame=el("iframe",{sandbox:"allow-scripts",title:pkg.game.name,class:"game-frame",referrerpolicy:"no-referrer"});
        const send=(type,data)=>frame.contentWindow?.postMessage({type,data},"*");
        const report=message=>send("message",{type:"game_error",message});
        window.onmessage=({source,data})=>{
            if(!frame.isConnected||source!==frame.contentWindow||!data)return;
            if(data.type==="ready"&&!socket){
                frame.contentWindow.postMessage({type:"init",uid:state.uid,room,instance:id},"*");
                const ws=socket=new WebSocket((location.protocol==="https:"?"wss://":"ws://")+location.host+"/ws/"+id);
                ws.onopen=async()=>{
                    try{
                        const {ticket}=await api("/api/instances/"+id+"/ticket");
                        if(socket===ws)ws.send(JSON.stringify({type:"login",uid:state.uid,ticket}));
                    }catch(e){report(e.message);ws.close()}
                };
                ws.onmessage=e=>{if(socket===ws)send("message",JSON.parse(e.data))};
                ws.onclose=()=>send("message",{type:"disconnect"});
            }else if(data.type==="action"&&socket?.readyState===1){
                socket.send(JSON.stringify({type:"game",data:data.data}));
            }else if(data.type==="back")go("room/"+rid);
            else if(data.type==="again"&&room.host_uid===state.uid&&confirm("重新开局？"))startGame(rid);
        };
        frame.srcdoc='<meta http-equiv="Content-Security-Policy" content="default-src \'none\'; script-src \'unsafe-inline\'; style-src \'unsafe-inline\'; img-src data:; font-src data:; base-uri \'none\'; form-action \'none\'">'+pkg.html;
        page().replaceChildren(el("div",{class:"page-line"},[button("← 房间",()=>go("room/"+rid)),el("strong",{},pkg.game.name),button("游戏规则",()=>rules(pkg.game))]),frame);
    }
    function render() {
        const hash = location.hash || "#login";
        // Capture the route name in m[1] and the optional numeric id in m[2].
        // m[1] must be the bare segment ("room"/"game"/...) so the switch works.
        const m = hash.match(/^#(login|register|lobby|room|game|create|profile|friends)(?:\/(\d+))?$/);
        if (!m) { location.hash = state.token ? "#lobby" : "#login"; return; }
        if (state.token && (hash === "#login" || hash === "#register" || hash === "")) {
            location.hash = "#lobby"; return;
        }
        if (!state.token && (hash !== "#login" && hash !== "#register")) {
            location.hash = "#login"; return;
        }

        clearInterval(socialTimer);
        ++socialSeq;
        if (!state.token) social = null;
        else {
            if (m[1] !== "create") syncFriends().catch(e=>{if(location.hash==="#friends")fail(e)});
            socialTimer = setInterval(()=>syncFriends().catch(()=>{}),10000);
        }
        clearInterval(refresh);
        stopRoomPolling();
        socket?.close();socket=null;window.onmessage=null;
        document.querySelectorAll("dialog").forEach(d=>d.close());
        $("#topbar").classList.toggle("hidden",!state.token);
        $("#user-info").textContent=state.nickname;
        $$("[data-nav]").forEach(a=>a.classList.toggle("active",a.dataset.nav===m[1]));
        page().replaceChildren();
        switch(m[1]){
          case "login":case "register":renderAuth();break;
          case "lobby":renderLobby().catch(fail);break;
          case "profile":renderProfile().catch(fail);break;
          case "create":renderCreate().catch(fail);break;
          case "friends":renderFriends();break;
          case "room":case "game":
            if(!m[2])return go("lobby");
            (m[1]==="room"?renderRoom:renderGame)(Number(m[2])).catch(fail);
        }
    }
    window.addEventListener("hashchange",render);
    document.addEventListener("DOMContentLoaded",()=>{
        $("#logout").onclick=e=>{e.preventDefault();logout()};
        render();
    });
})();
