use super::*;
#[derive(Deserialize)]
pub(super) struct RequestReset {
    username: String,
}
#[derive(Deserialize)]
pub(super) struct Reset {
    username: String,
    code: String,
    password: String,
    confirm: String,
}

pub(super) async fn request(
    State(s): State<SharedState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(p): Json<RequestReset>,
) -> Reply {
    if !s.admin.reset.check(addr.ip()).await {
        return Err(Error::RateLimited);
    }
    sqlx::query("INSERT OR REPLACE INTO resets(uid,status)
        SELECT id,'pending' FROM users WHERE username=? AND NOT EXISTS
        (SELECT 1 FROM resets WHERE uid=users.id AND (status='pending' OR (status='issued' AND expires>unixepoch())))")
        .bind(p.username).execute(&s.db).await?;
    Ok(ok())
}

pub(super) async fn issue(db: &SqlitePool, id: i64, approval: bool) -> Result<String, Error> {
    let code = session::generate_token()[..24].to_owned();
    let sql = if approval {
        "UPDATE resets SET status='issued',digest=?,expires=unixepoch()+900,failures=0 WHERE request_id=? AND status='pending'"
    } else {
        "INSERT OR REPLACE INTO resets(uid,status,digest,expires) SELECT id,'issued',?,unixepoch()+900 FROM users WHERE id=?"
    };
    if sqlx::query(sql)
        .bind(digest(&code))
        .bind(id)
        .execute(db)
        .await?
        .rows_affected()
        != 1
    {
        return Err(invalid());
    }
    Ok(code)
}

pub(super) async fn confirm(
    State(s): State<SharedState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(p): Json<Reset>,
) -> Reply {
    if !s.admin.reset.check(addr.ip()).await {
        return Err(Error::RateLimited);
    }
    validate(&p.password, &p.confirm)?;
    let mut tx = s.db.begin().await?;
    let key = digest(p.code.trim());
    let result:Option<(i64,bool)>=sqlx::query_as("UPDATE resets SET
        status=CASE WHEN digest=? THEN 'used' WHEN failures>=4 THEN 'locked' ELSE 'issued' END,
        failures=failures+1
        WHERE uid=(SELECT id FROM users WHERE username=?) AND status='issued' AND expires>unixepoch()
        RETURNING uid,status='used'").bind(key).bind(p.username).fetch_optional(&mut *tx).await?;
    let Some((uid, true)) = result else {
        tx.commit().await?;
        return Err(Error::InvalidCredentials);
    };
    replace_password(&s, tx, uid, &p.password).await
}

pub(super) async fn change(
    State(s): State<SharedState>,
    user: CurrentUser,
    Json(p): Json<Change>,
) -> Reply {
    validate(&p.password, &p.confirm)?;
    if p.password == p.current {
        return Err(invalid());
    }
    let mut tx = s.db.begin().await?;
    let hash: String = sqlx::query_scalar("SELECT password_hash FROM users WHERE id=?")
        .bind(user.uid)
        .fetch_one(&mut *tx)
        .await?;
    if !password::verify_password(&p.current, &hash)? {
        return Err(Error::InvalidCredentials);
    }
    replace_password(&s, tx, user.uid, &p.password).await
}

async fn replace_password(
    s: &SharedState,
    mut tx: sqlx::Transaction<'_, sqlx::Sqlite>,
    uid: i64,
    p: &str,
) -> Reply {
    sqlx::query("UPDATE users SET password_hash=? WHERE id=?")
        .bind(password::hash_password(p)?)
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE resets SET digest=NULL,status='used' WHERE uid=? AND status IN ('issued','pending','used')").bind(uid).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM sessions WHERE user_id=?")
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    s.instances.revoke(uid, None, None).await;
    Ok(ok())
}
