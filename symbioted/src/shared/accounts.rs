//! Ceremony state and unclaimed device codes live only on this gateway.
use super::{
    api::App,
    state::{open, token},
    *,
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use webauthn_rs::prelude::*;

enum Step {
    Register(String, PasskeyRegistration),
    Login(PasskeyAuthentication),
}
struct Challenge {
    user: String,
    uid: String,
    step: Step,
    until: u64,
}
struct Pair {
    proof: String,
    label: String,
    segment: String,
    browser: Option<String>,
    until: u64,
}
#[derive(Default)]
struct Pending {
    challenges: HashMap<String, Challenge>,
    pairs: HashMap<String, Pair>,
}
pub(super) struct Accounts {
    site: Webauthn,
    pending: Mutex<Pending>,
}
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Request {
    Session,
    SignOut,
    Begin {
        user: String,
        invite: Option<String>,
    },
    Finish {
        id: String,
        credential: Value,
    },
    Pair {
        label: String,
        segment: String,
        proof: String,
    },
    Preview {
        code: String,
    },
    Confirm {
        code: String,
    },
    Claim {
        code: String,
        secret: String,
    },
}

fn issue(
    db: &Connection,
    user: &str,
    label: &str,
    segment: Option<&str>,
) -> Result<(String, String)> {
    let id = Uuid::new_v4().to_string();
    let secret = token();
    db.execute(
        "INSERT INTO clients VALUES(?,?,?,?,?,?)",
        params![
            id,
            digest(&secret),
            user,
            label,
            segment,
            now() as i64
                + if segment.is_some() {
                    30 * 86_400_000
                } else {
                    3_600_000
                }
        ],
    )?;
    Ok((id, secret))
}
fn browser(db: &Connection, headers: &HeaderMap) -> Result<(String, String, String)> {
    let raw = headers
        .get(header::COOKIE)
        .context("missing cookie")?
        .to_str()?;
    let secret = raw
        .split(';')
        .find_map(|s| s.trim().strip_prefix("__Host-sym="))
        .context("sign in")?;
    let (id, actor) = db.query_row(
        "SELECT id,actor FROM clients WHERE digest=? AND segment IS NULL AND expires>?",
        params![digest(secret), now() as i64],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((id, actor, digest(format!("symbiote-csrf:{secret}"))))
}

pub(super) fn verified(db: &Connection, headers: &HeaderMap) -> Result<(String, String)> {
    let (id, actor, csrf) = browser(db, headers)?;
    ensure!(
        headers
            .get("x-symbiote-csrf")
            .is_some_and(|v| v == csrf.as_str()),
        "invalid CSRF token"
    );
    Ok((id, actor))
}

pub(super) fn segments(db: &Connection, actor: &str) -> Result<Vec<String>> {
    let mut q = db.prepare(
                    "SELECT DISTINCT g.segment FROM grants g JOIN available_workspaces w ON g.worker=w.name
                     WHERE g.actor=? AND g.permission='member'
                     AND EXISTS(SELECT 1 FROM grants d WHERE d.actor=g.actor AND d.segment=g.segment
                     AND d.worker=g.worker AND d.permission='discover')
                     UNION SELECT 'lab' FROM accounts WHERE name=?1 AND owner AND EXISTS(SELECT 1 FROM settings WHERE name IN ('managed-owner','desktop-owner'))
                     ORDER BY 1 LIMIT 256")?;
    let segments = q
        .query_map([actor], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(segments)
}

impl Accounts {
    pub fn new(origin: &str) -> Result<Self> {
        let url = Url::parse(origin)?;
        ensure!(
            (url.scheme() == "https" || local_origin(&url))
                && url.origin().ascii_serialization() == origin,
            "expected canonical HTTPS or localhost origin"
        );
        let site = WebauthnBuilder::new(url.domain().context("expected DNS origin")?, &url)?
            .rp_name("Symbiote")
            .build()?;
        Ok(Self {
            site,
            pending: Mutex::default(),
        })
    }
    fn handle(&self, dir: &Path, headers: &HeaderMap, req: Request) -> Result<Response> {
        let mut db = open(dir)?;
        let mut pending = self.pending.lock().unwrap();
        pending.challenges.retain(|_, v| v.until > now());
        pending.pairs.retain(|_, v| v.until > now());
        let until = now() + 120_000;
        let data = match req {
            Request::Session => {
                let (_, actor, csrf) = browser(&db, headers)?;
                let segments = segments(&db, &actor)?;
                json!({"actor":actor,"segments":segments,"csrf":csrf})
            }
            Request::SignOut => {
                let (id, _) = verified(&db, headers)?;
                db.execute("DELETE FROM clients WHERE id=?", [id])?;
                return Ok((
                    [(
                        header::SET_COOKIE,
                        "__Host-sym=; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age=0",
                    )],
                    StatusCode::NO_CONTENT,
                )
                    .into_response());
            }
            Request::Begin { user, invite } => {
                name(&user)?;
                ensure!(pending.challenges.len() < 128, "busy");
                let (uid, key): (String, Option<String>) = db.query_row(
                    "SELECT uid,passkey FROM accounts WHERE name=?",
                    [&user],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                let (options, step) = if let Some(invite) = invite {
                    let hash = digest(invite);
                    db.query_row(
                        "SELECT 1 FROM accounts WHERE uid=? AND invite=? AND expiry>? AND passkey IS NULL",
                        params![uid,hash,now() as i64],|_|Ok(()))?;
                    let (options, step) =
                        self.site
                            .start_passkey_registration(uid.parse()?, &user, &user, None)?;
                    (json!(options), Step::Register(hash, step))
                } else {
                    let (options, step) =
                        self.site
                            .start_passkey_authentication(&[serde_json::from_str(
                                &key.context("register first")?,
                            )?])?;
                    (json!(options), Step::Login(step))
                };
                let id = token();
                pending.challenges.insert(
                    id.clone(),
                    Challenge {
                        user,
                        uid,
                        step,
                        until,
                    },
                );
                json!({"id":id,"options":options})
            }
            Request::Finish { id, credential } => {
                let ch = pending.challenges.remove(&id).context("expired")?;
                let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                match ch.step {
                    Step::Register(hash, state) => {
                        let key = self.site.finish_passkey_registration(
                            &serde_json::from_value(credential)?,
                            &state,
                        )?;
                        let raw: &[u8] = key.cred_id().as_ref();
                        let changed = tx.execute(
                            "UPDATE accounts SET passkey=?,credential=?,invite=NULL,expiry=NULL
                             WHERE uid=? AND invite=? AND expiry>?",
                            params![
                                serde_json::to_string(&key)?,
                                raw,
                                ch.uid,
                                hash,
                                now() as i64
                            ],
                        )?;
                        ensure!(changed == 1, "expired");
                    }
                    Step::Login(state) => {
                        let result = self.site.finish_passkey_authentication(
                            &serde_json::from_value(credential)?,
                            &state,
                        )?;
                        let stored: String = tx.query_row(
                            "SELECT passkey FROM accounts WHERE uid=?",
                            [&ch.uid],
                            |r| r.get(0),
                        )?;
                        let mut key: Passkey = serde_json::from_str(&stored)?;
                        key.update_credential(&result).context("wrong credential")?;
                        tx.execute(
                            "UPDATE accounts SET passkey=? WHERE uid=?",
                            params![serde_json::to_string(&key)?, ch.uid],
                        )?;
                    }
                }
                let (_, s) = issue(&tx, &ch.user, "browser", None)?;
                tx.commit()?;
                let cookie = format!(
                    "__Host-sym={s}; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age=3600"
                );
                return Ok((
                    [(header::SET_COOKIE, cookie)],
                    Json(json!({"actor":ch.user})),
                )
                    .into_response());
            }
            Request::Pair {
                label,
                segment,
                proof,
            } => {
                name(&label)?;
                name(&segment)?;
                ensure!(proof.len() == 64 && pending.pairs.len() < 128, "busy");
                let code = Uuid::new_v4().simple().to_string()[..12].to_owned();
                pending.pairs.insert(
                    code.clone(),
                    Pair {
                        proof,
                        label,
                        segment,
                        browser: None,
                        until,
                    },
                );
                json!({"code":code})
            }
            Request::Preview { code } => {
                let (_, actor) = verified(&db, headers)?;
                let p = pending.pairs.get(&code).context("expired")?;
                ensure!(p.browser.is_none(), "already paired");
                json!({"actor":actor,"segment":p.segment,"label":p.label})
            }
            Request::Confirm { code } => {
                let (id, _) = verified(&db, headers)?;
                let p = pending.pairs.get_mut(&code).context("expired")?;
                ensure!(p.browser.is_none(), "already paired");
                p.browser = Some(id);
                json!({"ok":true})
            }
            Request::Claim { code, secret } => {
                let p = pending.pairs.get(&code).context("expired")?;
                ensure!(digest(secret) == p.proof, "invalid proof");
                let Some(browser) = &p.browser else {
                    return Ok(Json(json!({"pending":true})).into_response());
                };
                let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                let actor: String = tx.query_row(
                    "SELECT actor FROM clients WHERE id=? AND segment IS NULL AND expires>?",
                    params![browser, now() as i64],
                    |r| r.get(0),
                )?;
                let (id, s) = issue(&tx, &actor, &p.label, Some(&p.segment))?;
                tx.commit()?;
                pending.pairs.remove(&code);
                json!({"actor":actor,"client":id,"token":s})
            }
        };
        Ok(Json(data).into_response())
    }
}

pub(super) async fn auth(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Json(req): Json<Request>,
) -> Response {
    let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok());
    if origin != Some(&app.cfg.origin)
        && (origin.is_some() || !matches!(req, Request::Pair { .. } | Request::Claim { .. }))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    app.auth
        .handle(&app.dir, &headers, req)
        .unwrap_or_else(|_| StatusCode::UNAUTHORIZED.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invitation_and_challenge_are_invalidated_on_recovery() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = &tmp.path().canonicalize()?;
        let db = state::init(dir)?;
        let site = Accounts::new("https://gateway.test")?;
        let user = "ari";
        let uid = Uuid::new_v4().to_string();
        db.execute(
            "INSERT INTO accounts(name,uid,owner,invite,expiry) VALUES(?,?,1,?,0)",
            params![user, uid, digest("invitation")],
        )?;
        let begin = || {
            site.handle(
                dir,
                &HeaderMap::new(),
                Request::Begin {
                    user: user.into(),
                    invite: Some("invitation".into()),
                },
            )
        };
        assert!(begin().is_err());
        db.execute("UPDATE accounts SET expiry=?", [now() as i64 + 30_000])?;
        assert!(begin().is_ok());
        let (_, token) = issue(&db, user, "terminal", Some("lab"))?;
        assert!(state::Client::from_token(&db, &token).is_ok());
        state::admin(dir, "recover", &[user])?;
        assert!(state::Client::from_token(&db, &token).is_err());
        assert!(begin().is_err());
        assert!(
            db.query_row("SELECT 1 FROM accounts WHERE uid=?", [uid], |_| Ok(()))
                .is_err()
        );
        Ok(())
    }
}
