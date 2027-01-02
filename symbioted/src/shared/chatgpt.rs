//! Personal, gateway-local Sign in with ChatGPT. The registration belongs to
//! one owner UID. No token import, configurable issuer, or billing fallback.
use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use reqwest::{Client, Url};
use serde_json::{Value, json};

const ISSUER: &str = "https://auth.openai.com";
const TOKEN: &str = "https://auth.openai.com/api/accounts/oauth/token";
const RESOURCE: &str = "https://api.openai.com/v1";
const FILE: &str = "chatgpt.json";
const NEW: &str = "dynamic_agent_client";
const SCOPE: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";

#[derive(Serialize, Deserialize)]
struct Registration {
    uid: String,
    client_id: String,
    subject: String,
    email: String,
    session: Option<Tokens>,
}

#[derive(Serialize, Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: String,
    expires: u64,
    scope: String,
}

fn client() -> Result<Client> {
    Ok(Client::builder()
        .http1_only()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(10))
        .build()?)
}

async fn fetch(request: reqwest::RequestBuilder) -> Result<Value> {
    let mut response = request.send().await?.error_for_status()?;
    let mut bytes = vec![];
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            bytes.len() + chunk.len() <= 2 * 1024 * 1024,
            "oversize response"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn field<'a>(data: &'a Value, name: &str) -> Result<&'a str> {
    data[name]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("Missing sign-in field")
}

fn load(dir: &Path) -> Result<Registration> {
    Ok(serde_json::from_slice(&read(&dir.join(FILE))?)?)
}

fn owner(dir: &Path) -> Result<String> {
    Ok(state::open(dir)?.query_row("SELECT uid FROM accounts WHERE owner", [], |r| r.get(0))?)
}

fn save(dir: &Path, account: &Registration) -> Result<()> {
    setup::replace(dir, FILE, &serde_json::to_value(account)?)
}

pub(super) fn info(dir: &Path) -> Value {
    match load(dir) {
        Ok(account) => json!({"email":account.email,"connected":account.session.is_some() &&
            owner(dir).is_ok_and(|uid|uid == account.uid)}),
        Err(_) => Value::Null,
    }
}

pub(super) struct Attempt {
    state: String,
    nonce: String,
    verifier: String,
    redirect: String,
    uid: String,
    prior: Option<Registration>,
}

pub(super) fn start(dir: &Path, host: &str) -> Result<(Attempt, Value)> {
    let _guard = lock(dir).context("Stop the gateway to link a plan")?;
    let path = dir.join("chatgpt-host");
    if !path.try_exists()? {
        create(&path, format!("urn:uuid:{}", Uuid::new_v4()).as_bytes())?;
    }
    let host_id = String::from_utf8(read(&path)?)?;
    let prior = path
        .with_file_name(FILE)
        .try_exists()?
        .then(|| load(dir))
        .transpose()?;
    let attempt = Attempt {
        state: state::token(),
        nonce: state::token(),
        verifier: state::token(),
        redirect: format!("http://{host}/auth/callback"),
        uid: owner(dir)?,
        prior,
    };
    let mut url = Url::parse("https://auth.openai.com/api/accounts/authorize")?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair(
            "client_id",
            attempt.prior.as_ref().map_or(NEW, |a| &a.client_id),
        )
        .append_pair("ext_agent_host_id", &host_id)
        .append_pair("redirect_uri", &attempt.redirect)
        .append_pair("state", &attempt.state)
        .append_pair("nonce", &attempt.nonce)
        .append_pair("code_challenge_method", "S256")
        .append_pair(
            "code_challenge",
            &B64.encode(Sha256::digest(attempt.verifier.as_bytes())),
        )
        .append_pair("scope", SCOPE)
        .append_pair("resource", RESOURCE);
    if attempt.prior.is_none() {
        url.query_pairs_mut()
            .append_pair("agent_name_hint", "Symbiote");
    }
    Ok((attempt, json!({"url":url.as_str()})))
}

#[derive(Deserialize)]
pub(super) struct Callback {
    state: String,
    code: Option<String>,
    client_id: Option<String>,
    error: Option<String>,
}

impl Attempt {
    pub(super) fn matches(&self, callback: &Callback) -> bool {
        self.state == callback.state
    }

    pub(super) async fn finish(self, dir: &Path, callback: Callback) -> Result<()> {
        let _guard = lock(dir)?;
        ensure!(
            self.matches(&callback) && callback.error.is_none() && owner(dir)? == self.uid,
            "Invalid authorization"
        );
        let code = callback.code.context("Missing code")?;
        let id = callback
            .client_id
            .or_else(|| self.prior.as_ref().map(|v| v.client_id.clone()))
            .context("No registration")?;
        ensure!(
            !id.is_empty() && id != NEW && self.prior.as_ref().is_none_or(|a| a.client_id == id),
            "Unexpected client"
        );
        let http = client()?;
        let result = fetch(http.post(TOKEN).form(&[
            ("grant_type", "authorization_code"),
            ("client_id", &id),
            ("code", &code),
            ("code_verifier", &self.verifier),
            ("redirect_uri", &self.redirect),
            ("resource", RESOURCE),
        ]))
        .await?;
        let keys = fetch(http.get("https://auth.openai.com/.well-known/jwks.json")).await?;
        let claims = verify(field(&result, "id_token")?, &keys, &id, &self.nonce)?;
        let subject = field(&claims, "sub")?.to_owned();
        ensure!(
            self.prior.as_ref().is_none_or(|a| a.subject == subject),
            "Wrong account"
        );
        let session = Tokens::parse(&result, None)?;
        save(
            dir,
            &Registration {
                uid: self.uid,
                client_id: id,
                subject,
                email: field(&claims, "email")?.to_owned(),
                session: Some(session),
            },
        )
    }
}

fn verify(jwt: &str, jwks: &Value, id: &str, nonce: &str) -> Result<Value> {
    let (signed, sig) = jwt.rsplit_once('.').context("Invalid ID token")?;
    let (header, payload) = signed.split_once('.').context("Invalid ID token")?;
    let header: Value = serde_json::from_slice(&B64.decode(header)?)?;
    let kid = field(&header, "kid")?;
    ensure!(
        header["alg"] == "RS256" && header.get("crit").is_none(),
        "Unsupported ID token"
    );
    let key = jwks["keys"]
        .as_array()
        .context("Missing keys")?
        .iter()
        .find(|k| {
            k["kid"] == kid
                && k["kty"] == "RSA"
                && k.get("alg").is_none_or(|v| v == "RS256")
                && k.get("use").is_none_or(|v| v == "sig")
        })
        .context("Unknown signing key")?;
    ring::signature::RsaPublicKeyComponents {
        n: B64.decode(field(key, "n")?)?,
        e: B64.decode(field(key, "e")?)?,
    }
    .verify(
        &ring::signature::RSA_PKCS1_2048_8192_SHA256,
        signed.as_bytes(),
        &B64.decode(sig)?,
    )
    .map_err(|_| anyhow::anyhow!("Invalid signature"))?;
    let claims: Value = serde_json::from_slice(&B64.decode(payload)?)?;
    let aud = &claims["aud"];
    ensure!(
        claims["iss"] == ISSUER
            && claims["nonce"] == nonce
            && (aud == id
                || aud
                    .as_array()
                    .is_some_and(|list| list.len() == 1 && list[0] == id))
            && claims.get("azp").is_none_or(|v| v == id)
            && claims["exp"].as_u64().is_some_and(|end| end > now() / 1000),
        "Invalid identity"
    );
    Ok(claims)
}

impl Tokens {
    fn parse(data: &Value, old: Option<&Tokens>) -> Result<Self> {
        let scope = data["scope"]
            .as_str()
            .or_else(|| old.map(|t| t.scope.as_str()))
            .context("No plan permission")?;
        for required in ["chatgpt.tokens.use.direct", "resource.invoke"] {
            ensure!(
                scope.split_ascii_whitespace().any(|s| s == required),
                "Plan permission unavailable"
            );
        }
        ensure!(
            field(data, "token_type")?.eq_ignore_ascii_case("bearer"),
            "Invalid token type"
        );
        let expires = data["expires_in"]
            .as_u64()
            .filter(|&s| s > 0)
            .context("Missing expiry")?;
        let access_token = field(data, "access_token")?;
        ensure!(
            access_token.is_ascii() && access_token.len() <= 16384,
            "Invalid access token"
        );
        Ok(Self {
            access_token: access_token.into(),
            refresh_token: data["refresh_token"]
                .as_str()
                .or_else(|| old.map(|t| t.refresh_token.as_str()))
                .filter(|s| !s.is_empty())
                .context("Missing refresh token")?
                .into(),
            scope: scope.into(),
            expires: (now() / 1000).saturating_add(expires),
        })
    }
}

pub(super) fn binding(dir: &Path, uid: &str) -> Result<String> {
    let account = load(dir)?;
    ensure!(
        account.uid == uid && account.session.is_some(),
        "Sign in on the gateway"
    );
    Ok(digest(serde_json::to_vec(&(
        uid,
        account.client_id,
        account.subject,
    ))?))
}

// The running gateway or the local setup command also holds the directory
// lock. Serialize refresh-token rotation among concurrent inference calls.
pub(crate) async fn token(dir: &Path, uid: &str) -> Result<String> {
    static REFRESH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = REFRESH.lock().await;
    let mut account = load(dir)?;
    ensure!(account.uid == uid && owner(dir)? == uid, "Wrong owner");
    let session = account.session.as_mut().context("Sign in on the gateway")?;
    if session.expires <= now() / 1000 + 60 {
        let result = fetch(client()?.post(TOKEN).form(&[
            ("grant_type", "refresh_token"),
            ("client_id", &account.client_id),
            ("refresh_token", &session.refresh_token),
            ("resource", RESOURCE),
        ]))
        .await?;
        *session = Tokens::parse(&result, Some(session))?;
        save(dir, &account)?;
    }
    Ok(account.session.unwrap().access_token)
}

pub(super) async fn models(dir: &Path) -> Result<Value> {
    let _guard = lock(dir)?;
    let key = token(dir, &owner(dir)?).await?;
    let data = fetch(
        client()?
            .get("https://api.openai.com/v1/models")
            .bearer_auth(key),
    )
    .await?;
    let list = data["models"]
        .as_array()
        .context("Missing models")?
        .iter()
        .filter(|m| m["visibility"] == "list")
        .filter_map(|m| Some((m["slug"].as_str()?, m["display_name"].as_str()?)))
        .take(128)
        .collect::<Vec<_>>();
    ensure!(!list.is_empty(), "No available models");
    Ok(json!({"models":list}))
}

async fn revoke(account: &Registration, session: &Tokens) -> Result<()> {
    let http = client()?;
    let discovery =
        fetch(http.get("https://auth.openai.com/.well-known/openid-configuration")).await?;
    let endpoint = Url::parse(field(&discovery, "revocation_endpoint")?)?;
    ensure!(
        endpoint.origin().ascii_serialization() == ISSUER,
        "Invalid revocation endpoint"
    );
    let response = http
        .post(endpoint)
        .form(&[
            ("token", session.refresh_token.as_str()),
            ("token_type_hint", "refresh_token"),
            ("client_id", &account.client_id),
        ])
        .send()
        .await?;
    ensure!(response.status() == 200, "Revocation not confirmed");
    Ok(())
}

pub(super) async fn logout(dir: &Path) -> Result<Value> {
    let _guard = lock(dir)?;
    let mut account = load(dir)?;
    let session = account.session.take().context("Already disconnected")?;
    // A failed remote revocation must not leave this application signed in.
    save(dir, &account)?;
    Ok(json!({"revoked":revoke(&account,&session).await.is_ok()}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{ModelRequest, profile::ChatCompletions};

    #[test]
    fn authorization_is_host_stable_and_every_attempt_is_fresh() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = &root.path().canonicalize()?;
        state::administer(dir, "bootstrap", &["owner"])?;
        let query = || -> Result<std::collections::BTreeMap<String, String>> {
            let (_, url) = start(dir, "127.0.0.1:9123")?;
            let url = Url::parse(field(&url, "url")?)?;
            assert_eq!(url.origin().ascii_serialization(), ISSUER);
            Ok(url.query_pairs().into_owned().collect())
        };
        let a = query()?;
        let b = query()?;
        assert_eq!(a["ext_agent_host_id"], b["ext_agent_host_id"]);
        assert_eq!(a["client_id"], NEW);
        assert_eq!(a["redirect_uri"], "http://127.0.0.1:9123/auth/callback");
        for key in ["nonce", "state", "code_challenge"] {
            assert_ne!(a[key], b[key]);
        }
        assert!(!a.contains_key("code_verifier"));
        assert!(verify("e30.e30.invalid", &json!({}), "app", "n").is_err());
        Ok(())
    }

    #[test]
    fn consent_rotation_owner_binding_and_prompt_only_payload() -> Result<()> {
        let mut result = json!({"token_type":"Bearer","access_token":"fixture","refresh_token":"refresh",
            "expires_in":3600,"scope":"openid email profile"});
        assert!(Tokens::parse(&result, None).is_err());
        result["scope"] = json!(SCOPE);
        let first = Tokens::parse(&result, None)?;
        result["scope"] = Value::Null;
        result["refresh_token"] = json!("rotated");
        let next = Tokens::parse(&result, Some(&first))?;
        assert_eq!(next.refresh_token, "rotated");
        let root = tempfile::tempdir()?;
        let dir = &root.path().canonicalize()?;
        state::administer(dir, "bootstrap", &["ari"])?;
        let uid = owner(dir)?;
        save(
            dir,
            &Registration {
                uid: uid.clone(),
                client_id: "issued".into(),
                subject: "subject".into(),
                email: "test@example.invalid".into(),
                session: Some(next),
            },
        )?;
        assert!(binding(dir, "other").is_err());
        assert!(binding(dir, &uid).is_ok());
        assert!(!info(dir).to_string().contains("rotated"));
        let provider = ChatCompletions::chatgpt(dir, &uid, "model")?;
        let mut request = ModelRequest {
            instruction: "instruction".into(),
            tools: vec![],
            history: "prior".into(),
            user: "hi".into(),
            reply_tokens: 123,
            observations: vec![],
        };
        let body: Value = serde_json::from_slice(&provider.profile.body(&request)?)?;
        assert_eq!(
            body,
            json!({"instructions":"instruction","model":"model","max_output_tokens":123,"store":false,"stream":true,
            "input":[{"role":"user","content":"prior"},{"role":"user","content":"hi"}]})
        );
        request.tools.push("read".into());
        assert!(provider.profile.body(&request).is_err());
        state::administer(dir, "recover", &["ari"])?;
        assert!(binding(dir, &owner(dir)?).is_err());
        Ok(())
    }
}
