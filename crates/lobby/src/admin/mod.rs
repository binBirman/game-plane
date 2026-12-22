mod accounts;
mod dashboard;
pub(crate) mod packages;
mod trial;
use crate::{
    auth::{extractor::CurrentUser, password, session},
    http::error::ApiError as Error,
    ratelimit::RateLimiter,
    state::SharedState,
};
use axum::{
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, Method},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use std::{
    io::Write,
    net::{IpAddr, SocketAddr},
    sync::{atomic::AtomicUsize, Arc},
    time::Duration,
};

type Reply = Result<Json<Value>, Error>;
const INITIAL: &str = "admin-initial-password";
pub struct Admin {
    mode: String,
    package_limit: RateLimiter,
    trial: tokio::sync::Mutex<Option<trial::Trial>>,
    login: RateLimiter,
    reset: RateLimiter,
    pub connections: AtomicUsize,
}

impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        tracing::error!(error=%e,"database operation failed");
        Self::Internal(anyhow::anyhow!("database operation failed"))
    }
}
fn digest(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}
fn invalid() -> Error {
    Error::InvalidParams("操作无效或状态已变更".into())
}
fn ok() -> Json<Value> {
    Json(json!({"ok":true}))
}

pub async fn initialize(db: &SqlitePool, reset: bool) -> anyhow::Result<Arc<Admin>> {
    let mode = std::env::var("LOBBY_ADMIN_ACCESS").unwrap_or_else(|_| "public".into());
    anyhow::ensure!(
        matches!(mode.as_str(), "public" | "lan" | "localhost"),
        "invalid LOBBY_ADMIN_ACCESS"
    );
    sqlx::raw_sql(include_str!("schema.sql"))
        .execute(db)
        .await?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM admin_account)")
        .fetch_one(db)
        .await?;
    if reset || !exists {
        let temporary = session::generate_token()[..24].to_owned();
        let hash = password::hash_password(&temporary)?;
        let mut file = std::fs::OpenOptions::new();
        file.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            file.mode(0o600);
        }
        if reset && std::path::Path::new(INITIAL).exists() {
            std::fs::remove_file(INITIAL)?;
        }
        let mut out = file.open(INITIAL)?;
        writeln!(out, "{temporary}")?;
        drop(out);
        sqlx::query("INSERT OR REPLACE INTO admin_account(id,hash,must_change) VALUES(1,?,1)")
            .bind(hash)
            .execute(db)
            .await?;
        tracing::info!("temporary admin password saved in working directory: {INITIAL}");
    }
    Ok(Arc::new(Admin {
        mode,
        trial: Default::default(),
        package_limit: RateLimiter::new(Duration::from_secs(60), 16),
        login: RateLimiter::new(Duration::from_secs(60), 8),
        reset: RateLimiter::new(Duration::from_secs(60), 12),
        connections: AtomicUsize::new(0),
    }))
}

pub fn routes(state: SharedState) -> Router<SharedState> {
    let page = || async { Html(include_str!("index.html")) };
    Router::new()
        .route("/admin", get(page))
        .route("/admin/", get(page))
        .route("/api/admin/login", post(login))
        .route("/api/admin/session", get(status))
        .route("/api/admin/logout", post(logout))
        .route("/api/admin/password", post(change))
        .route("/api/admin/overview", get(dashboard::overview))
        .route("/api/admin/trial", get(trial::open))
        .route("/api/admin/action", post(dashboard::action))
        .route(
            "/api/admin/packages",
            post(packages::manage).layer(axum::extract::DefaultBodyLimit::max(34 * 1024 * 1024)),
        )
        .route_layer(middleware::from_fn_with_state(state, guard))
        .route("/api/password/requests", post(accounts::request))
        .route("/api/password/confirm", post(accounts::confirm))
        .route("/api/account/password", post(accounts::change))
        .route(
            "/api/account/profile",
            get(accounts::profile).post(accounts::update),
        )
        .route("/api/rooms/:room_id/package", get(packages::room_package))
}

fn header<'a>(h: &'a HeaderMap, k: &str) -> &'a str {
    h.get(k).and_then(|v| v.to_str().ok()).unwrap_or("")
}
#[derive(Clone)]
struct Access {
    ip: IpAddr,
    secure: bool,
    cookie: String,
    first: bool,
}

// Only a loopback reverse proxy may assert a TLS connection and client address.
async fn guard(
    State(s): State<SharedState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    mut req: Request,
    next: Next,
) -> Result<Response, Error> {
    let h = req.headers();
    let host = header(h, "host");
    let proto = header(h, "x-forwarded-proto");
    let loopback = peer.ip().is_loopback();
    let secure = loopback && proto == "https";
    let ip: IpAddr = if secure {
        header(h, "x-real-ip")
            .parse()
            .map_err(|_| Error::AdminDenied)?
    } else {
        let local = host
            .parse::<axum::http::uri::Authority>()
            .ok()
            .is_some_and(|a| matches!(a.host(), "localhost" | "127.0.0.1" | "[::1]"));
        if !loopback
            || !local
            || !proto.is_empty()
            || h.contains_key("x-real-ip")
            || h.contains_key("x-forwarded-for")
        {
            return Err(Error::AdminDenied);
        }
        peer.ip()
    };
    let private = match ip {
        IpAddr::V4(v) => v.is_private(),
        IpAddr::V6(v) => v.segments()[0] & 0xfe00 == 0xfc00,
    };
    if !ip.is_loopback() && (s.admin.mode == "localhost" || (s.admin.mode == "lan" && !private)) {
        return Err(Error::AdminDenied);
    }
    if req.method() == Method::POST {
        let scheme = if secure { "https" } else { "http" };
        if header(h, "origin") != format!("{scheme}://{host}")
            || header(h, "x-gameplane-admin") != "1"
        {
            return Err(Error::AdminDenied);
        }
    }
    let path = req.uri().path();
    let mut first = false;
    let cookie = digest(
        header(h, "cookie")
            .split(';')
            .find_map(|v| v.trim().strip_prefix("gp_admin="))
            .unwrap_or(""),
    );
    if path.starts_with("/api/") && path != "/api/admin/login" {
        first=sqlx::query_scalar("UPDATE admin_account SET seen=unixepoch() WHERE cookie=? AND issued>unixepoch()-28800 AND seen>unixepoch()-900 RETURNING must_change")
            .bind(&cookie).fetch_optional(&s.db).await?.ok_or(Error::InvalidCredentials)?;
        if first
            && !matches!(
                path,
                "/api/admin/session" | "/api/admin/password" | "/api/admin/logout"
            )
        {
            return Err(Error::AdminDenied);
        }
    }
    req.extensions_mut().insert(Access {
        ip,
        secure,
        cookie,
        first,
    });
    let mut out = next.run(req).await;
    out.headers_mut()
        .insert("cache-control", "no-store".parse().unwrap());
    out.headers_mut()
        .insert("x-frame-options", "DENY".parse().unwrap());
    Ok(out)
}
async fn audit(db: &SqlitePool, a: &Access, action: &str, target: &str) -> Result<(), Error> {
    sqlx::query("INSERT INTO admin_log(ip,action,target) VALUES(?,?,?)")
        .bind(a.ip.to_string())
        .bind(action)
        .bind(target)
        .execute(db)
        .await?;
    Ok(())
}
#[derive(Deserialize)]
struct Login {
    username: String,
    password: String,
}
async fn login(
    State(s): State<SharedState>,
    Extension(a): Extension<Access>,
    Json(p): Json<Login>,
) -> Result<Response, Error> {
    if !s.admin.login.check(a.ip).await {
        return Err(Error::RateLimited);
    }
    let hash: String = sqlx::query_scalar("SELECT hash FROM admin_account")
        .fetch_one(&s.db)
        .await?;
    if p.username != "admin" || !password::verify_password(&p.password, &hash)? {
        audit(&s.db, &a, "login_failed", "admin").await?;
        return Err(Error::InvalidCredentials);
    }
    let token = session::generate_token();
    let first:bool=sqlx::query_scalar("UPDATE admin_account SET cookie=?,issued=unixepoch(),seen=unixepoch() WHERE hash=? RETURNING must_change").bind(digest(&token)).bind(hash).fetch_optional(&s.db).await?.ok_or(Error::InvalidCredentials)?;
    audit(&s.db, &a, "login", "admin").await?;
    let secure = if a.secure { "; Secure" } else { "" };
    let cookie = format!(
        "gp_admin={token}; Path=/api/admin; HttpOnly; SameSite=Strict; Max-Age=28800{secure}"
    );
    Ok(([("set-cookie", cookie)], Json(json!({"must_change":first}))).into_response())
}
async fn status(Extension(a): Extension<Access>) -> Reply {
    Ok(Json(json!({"must_change":a.first})))
}
async fn logout(
    State(s): State<SharedState>,
    Extension(a): Extension<Access>,
) -> Result<Response, Error> {
    sqlx::query("UPDATE admin_account SET cookie=NULL WHERE cookie=?")
        .bind(&a.cookie)
        .execute(&s.db)
        .await?;
    audit(&s.db, &a, "logout", "admin").await?;
    Ok((
        [(
            "set-cookie",
            "gp_admin=; Path=/api/admin; HttpOnly; SameSite=Strict; Max-Age=0",
        )],
        ok(),
    )
        .into_response())
}
#[derive(Deserialize)]
struct Change {
    current: String,
    password: String,
    confirm: String,
}
fn validate(p: &str, c: &str) -> Result<(), Error> {
    if p != c || p.len() > 256 {
        return Err(Error::InvalidParams("密码不一致或过长".into()));
    }
    password::validate_strength(p).map_err(Error::WeakPassword)
}
async fn change(
    State(s): State<SharedState>,
    Extension(a): Extension<Access>,
    Json(p): Json<Change>,
) -> Reply {
    validate(&p.password, &p.confirm)?;
    if p.password == p.current || p.password.chars().count() < 12 {
        return Err(Error::WeakPassword(
            "新管理密码至少 12 位且不能与旧密码相同",
        ));
    }
    let old: String = sqlx::query_scalar("SELECT hash FROM admin_account")
        .fetch_one(&s.db)
        .await?;
    if !password::verify_password(&p.current, &old)? {
        return Err(Error::InvalidCredentials);
    }
    let changed =
        sqlx::query("UPDATE admin_account SET hash=?,cookie=NULL,must_change=0 WHERE cookie=?")
            .bind(password::hash_password(&p.password)?)
            .bind(&a.cookie)
            .execute(&s.db)
            .await?;
    if changed.rows_affected() != 1 {
        return Err(Error::InvalidCredentials);
    }
    if a.first {
        if let Err(e) = std::fs::remove_file(INITIAL) {
            tracing::warn!(error=%e,"remove expired bootstrap file")
        }
    }
    audit(&s.db, &a, "password", "admin").await?;
    Ok(ok())
}
pub async fn disabled(db: &SqlitePool) -> Result<Vec<String>, Error> {
    Ok(sqlx::query_scalar("SELECT game FROM disabled_games")
        .fetch_all(db)
        .await?)
}
pub async fn check_game(db: &SqlitePool, game: &str) -> Result<(), Error> {
    if disabled(db).await?.iter().any(|g| g == game) {
        return Err(Error::GameTypeUnsupported(game.into()));
    }
    Ok(())
}
