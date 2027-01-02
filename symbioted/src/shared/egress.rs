//! Gateway-only disclosure. No DNS, provider access or browser launch during review.
mod html;

use super::*;
use crate::protocol::{MAX_PREVIEW, SearchHit};
use reqwest::{Url, header};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::{
    net::{IpAddr, SocketAddr},
    time::Instant,
};

const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_ERROR_BYTES: usize = 64 * 1024;
const SEARCH_COUNT: u8 = 8;
const USER_AGENT: &str = "Symbiote/0.1 (+https://symbiote.nexus)";
const PAGE_ACCEPT: &str = "text/markdown, text/html;q=0.9, text/plain;q=0.8";

// Closed-vocabulary Brave Search API error codes. Raw error bodies never leave the gateway.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SearchError {
    RateLimited,
    QuotaLimited,
    CreditExhausted,
    UsageLimitExceeded,
    ApiKeyNotGranted,
    TokenInvalid,
    TokenInactive,
    Validation,
}

impl SearchError {
    fn from_code(code: &str) -> Option<Self> {
        match code {
            "RATE_LIMITED" => Some(Self::RateLimited),
            "QUOTA_LIMITED" => Some(Self::QuotaLimited),
            "CREDIT_EXHAUSTED" => Some(Self::CreditExhausted),
            "USAGE_LIMIT_EXCEEDED" => Some(Self::UsageLimitExceeded),
            "API_KEY_NOT_GRANTED" => Some(Self::ApiKeyNotGranted),
            "SUBSCRIPTION_TOKEN_INVALID" => Some(Self::TokenInvalid),
            "SUBSCRIPTION_TOKEN_INACTIVE" | "DEACTIVATED" => Some(Self::TokenInactive),
            "VALIDATION" => Some(Self::Validation),
            _ => None,
        }
    }

    fn code(self) -> &'static str {
        match self {
            Self::RateLimited => "rate_limited",
            Self::QuotaLimited => "quota_limited",
            Self::CreditExhausted => "credit_exhausted",
            Self::UsageLimitExceeded => "usage_limit_exceeded",
            Self::ApiKeyNotGranted => "api_key_not_granted",
            Self::TokenInvalid => "subscription_token_invalid",
            Self::TokenInactive => "subscription_token_inactive",
            Self::Validation => "validation",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::RateLimited => "rate limited (RATE_LIMITED)",
            Self::QuotaLimited => "quota exhausted (QUOTA_LIMITED)",
            Self::CreditExhausted => "credits exhausted (CREDIT_EXHAUSTED)",
            Self::UsageLimitExceeded => "usage limit exceeded (USAGE_LIMIT_EXCEEDED)",
            Self::ApiKeyNotGranted => "API key not granted (API_KEY_NOT_GRANTED)",
            Self::TokenInvalid => "invalid search API key (SUBSCRIPTION_TOKEN_INVALID)",
            Self::TokenInactive => "search API key inactive (SUBSCRIPTION_TOKEN_INACTIVE)",
            Self::Validation => "request validation failed (VALIDATION)",
        }
    }
}

// Only fixed, credential-free categories cross into notices and gateway logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Failure {
    Credential,
    Destination,
    Dns,
    Connect,
    Timeout,
    Transport,
    Redirect,
    HttpStatus(u16, Option<SearchError>),
    EncodedResponse,
    UnsupportedType,
    ResponseTooLarge,
    InvalidResponse,
    CredentialEcho,
    Browser,
    Stopped,
}

impl Failure {
    pub(super) fn code(self) -> String {
        match self {
            Self::Credential => "credential".into(),
            Self::Destination => "destination".into(),
            Self::Dns => "dns".into(),
            Self::Connect => "connect".into(),
            Self::Timeout => "timeout".into(),
            Self::Transport => "transport".into(),
            Self::Redirect => "redirect".into(),
            Self::HttpStatus(code, Some(err)) => format!("http_{code}_{}", err.code()),
            Self::HttpStatus(code, None) => format!("http_{code}"),
            Self::EncodedResponse => "encoded_response".into(),
            Self::UnsupportedType => "unsupported_type".into(),
            Self::ResponseTooLarge => "response_too_large".into(),
            Self::InvalidResponse => "invalid_response".into(),
            Self::CredentialEcho => "credential_echo".into(),
            Self::Browser => "browser".into(),
            Self::Stopped => "stopped".into(),
        }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::Credential => f.write_str("search credential unavailable"),
            Self::Destination => f.write_str("destination refused by policy"),
            Self::Dns => f.write_str("DNS lookup failed"),
            Self::Connect => f.write_str("connection failed"),
            Self::Timeout => f.write_str("request timed out"),
            Self::Transport => f.write_str("HTTP transport error"),
            Self::Redirect => f.write_str("redirect refused"),
            Self::HttpStatus(code, Some(err)) => write!(f, "HTTP {code} {}", err.label()),
            Self::HttpStatus(401, None) => f.write_str("HTTP 401 unauthorized"),
            Self::HttpStatus(402, None) => f.write_str("HTTP 402 payment required"),
            Self::HttpStatus(403, None) => f.write_str("HTTP 403 forbidden"),
            Self::HttpStatus(404, None) => f.write_str("HTTP 404 not found"),
            Self::HttpStatus(429, None) => f.write_str("HTTP 429 rate limited"),
            Self::HttpStatus(code, None) => write!(f, "HTTP {code}"),
            Self::EncodedResponse => f.write_str("compressed response unsupported"),
            Self::UnsupportedType => f.write_str("unsupported content type"),
            Self::ResponseTooLarge => f.write_str("response exceeded 4 MiB limit"),
            Self::InvalidResponse => f.write_str("invalid response format"),
            Self::CredentialEcho => f.write_str("credential echoed in response"),
            Self::Browser => f.write_str("browser inspection failed"),
            Self::Stopped => f.write_str("request stopped or timed out"),
        }
    }
}

impl std::error::Error for Failure {}

pub(super) struct Outcome {
    pub result: ToolResult,
    pub error: Option<Failure>,
}

#[derive(Default, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Web {
    search: Option<Search>,
    pages: bool,
    browser: bool,
    #[serde(skip)]
    managed: Option<Managed>,
}

#[derive(Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Managed {
    key: Option<Uuid>,
    pages: bool,
}

impl Managed {
    fn load(db: &Connection) -> Result<Self> {
        let raw: Option<String> = db
            .query_row(
                "SELECT value FROM settings WHERE name='web-tools'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(raw
            .map(|s| serde_json::from_str(&s))
            .transpose()?
            .unwrap_or_default())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    key: Option<String>,
    #[serde(default)]
    remove_key: bool,
    pages: Option<bool>,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    name: String,
    #[serde(default = "brave")]
    endpoint: String,
    secret_file: PathBuf,
}

fn brave() -> String {
    "https://api.search.brave.com/res/v1/web/search".into()
}

impl Web {
    pub fn configured(&self, dir: &Path, db: &Connection, managed: bool) -> Result<Self> {
        let mut web = self.clone();
        if managed {
            let config = Managed::load(db)?;
            if web.search.is_none()
                && let Some(id) = config.key
            {
                let search = Search {
                    name: "brave".into(),
                    endpoint: brave(),
                    secret_file: dir.join(id.to_string()),
                };
                // A missing or damaged credential must not break unrelated tools.
                if secret(&search).is_ok() {
                    web.search = Some(search);
                }
            }
            web.pages |= config.pages;
            web.managed = Some(config);
        }
        Ok(web)
    }

    pub fn current(&self, db: &Connection, tool: &str) -> Result<bool> {
        let Some(saved) = &self.managed else {
            return Ok(true);
        };
        let now = Managed::load(db)?;
        Ok(match tool {
            "web_search" => saved.key == now.key,
            "fetch_page" => saved.pages == now.pages,
            _ => true,
        })
    }

    pub fn describe(&self, dir: &Path, db: &Connection) -> Result<Value> {
        let web = self.configured(dir, db, true)?;
        Ok(json!({
            "search": web.search.as_ref().map(|s| &s.name),
            "external_search": self.search.is_some(),
            "has_key": web.managed.as_ref().is_some_and(|m| m.key.is_some()),
            "pages": web.pages, "external_pages": self.pages, "browser": self.browser
        }))
    }

    pub fn change(&self, dir: &Path, db: &mut Connection, change: Change) -> Result<()> {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut config = Managed::load(&tx)?;
        let old = config.key;
        if let Some(pages) = change.pages {
            ensure!(!self.pages, "Page retrieval is configured on the agent");
            config.pages = pages;
        }
        if change.remove_key {
            ensure!(change.key.is_none(), "Choose replace or remove");
            config.key = None;
        }
        if let Some(key) = &change.key {
            ensure!(self.search.is_none(), "Search is configured on the agent");
            validate_key(key)?;
            let id = Uuid::new_v4();
            create(&dir.join(id.to_string()), key.as_bytes())?;
            config.key = Some(id);
        }
        // Only the random file ID enters SQLite. Retire the prior key after
        // the transaction commits so a failed replacement leaves it usable.
        let save = || -> Result<()> {
            tx.execute(
                "INSERT OR REPLACE INTO settings VALUES('web-tools',?)",
                [serde_json::to_string(&config)?],
            )?;
            tx.commit()?;
            Ok(())
        };
        let result = save();
        if old != config.key
            && let Some(id) = if result.is_ok() { old } else { config.key }
            && let Err(err) = fs::remove_file(dir.join(id.to_string()))
            && err.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("Search key cleanup failed: {}", err.kind());
        }
        result
    }

    pub fn prepare(&mut self) -> Result<()> {
        if let Some(s) = &self.search {
            name(&s.name)?;
            let url = destination(&s.endpoint)?;
            ensure!(
                url.query().is_none() && s.secret_file.is_absolute(),
                "invalid search provider"
            );
            secret(s)?;
        }
        if self.browser {
            self.browser = super::browser::available();
            if !self.browser {
                eprintln!("Browser isolation unavailable. Browser disabled.")
            }
        }
        Ok(())
    }
    pub fn enabled(&self, tool: &str) -> bool {
        match tool {
            "web_search" => self.search.is_some(),
            "fetch_page" => self.pages,
            "browser" => self.browser,
            _ => false,
        }
    }
    pub fn review(&self, tool: &Tool) -> Result<Review> {
        tool.validate()?;
        ensure!(self.enabled(tool.name()), "disabled");
        let detail = match tool {
            Tool::WebSearch { .. } => {
                let s = self.search.as_ref().context("no search")?;
                format!(
                    "Send only the displayed query to {} at {} using its gateway credential.",
                    s.name, s.endpoint
                )
            }
            Tool::FetchPage { url } => format!(
                "GET {} on the gateway. Follow up to three public HTTPS redirects. Send no credentials.",
                destination(url)?
            ),
            Tool::Browser { url, submit, .. } => format!(
                "GET {} for a disposable offline browser. {}",
                destination(url)?,
                if *submit {
                    "Then POST exactly the displayed fields to this same URL."
                } else {
                    "Inspect and fill locally. No submission."
                }
            ),
            _ => bail!("unexpected tool"),
        };
        Ok(Review {
            revision: digest(serde_json::to_vec(&(tool, &detail))?),
            policy: "public-https-v1".into(),
            detail,
        })
    }

    pub fn execute(
        &self,
        tool: &Tool,
        deadline: Instant,
        allowed: impl Fn() -> bool,
    ) -> Result<Outcome> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let deadline = deadline.min(Instant::now() + Duration::from_secs(20));
        let live = || Instant::now() < deadline && allowed();
        let result = runtime.block_on(async {
            let future = async {
                match tool {
                    Tool::WebSearch { query } => {
                        let s = self.search.as_ref().ok_or(Failure::Credential)?;
                        let key = secret(s).map_err(|_| Failure::Credential)?;
                        let body = search_body(query)?;
                        let url = destination(&s.endpoint).map_err(|_| Failure::Destination)?;
                        let fetched = fetch(url, Request::Search(&key, body), &live).await?;
                        if fetched.body.contains(&key) {
                            return Err(Failure::CredentialEcho.into());
                        }
                        let result = search_hits(&fetched.body)?;
                        if serde_json::to_string(&result)?.contains(&key) {
                            return Err(Failure::CredentialEcho.into());
                        }
                        Ok(result)
                    }
                    Tool::FetchPage { url } => {
                        let url = destination(url).map_err(|_| Failure::Destination)?;
                        let fetched = fetch(url, Request::Page, &live).await?;
                        render_page(&fetched)
                    }
                    Tool::Browser {
                        url,
                        fields,
                        submit,
                    } => {
                        let url = destination(url).map_err(|_| Failure::Destination)?;
                        let fetched = fetch(url.clone(), Request::Html, &live).await?;
                        let text = super::browser::inspect(&fetched.body, tool, &live)
                            .map_err(|_| Failure::Browser)?;
                        if *submit {
                            let form = serde_urlencoded::to_string(
                                fields
                                    .iter()
                                    .map(|f| (&f.name, &f.value))
                                    .collect::<Vec<_>>(),
                            )?;
                            let reply = fetch(url, Request::Submit(form), &live).await?;
                            render_page(&reply)
                        } else {
                            page(&text)
                        }
                    }
                    _ => bail!("not a web action"),
                }
            };
            tokio::pin!(future);
            loop {
                if !live() {
                    return Err(Failure::Stopped.into());
                }
                if let Ok(r) = tokio::time::timeout(Duration::from_millis(50), &mut future).await {
                    return r;
                }
            }
        });
        runtime.shutdown_background();
        match result {
            Ok(result) => Ok(Outcome {
                result,
                error: None,
            }),
            Err(err) => match err.downcast_ref::<Failure>().copied().and_then(|failure| {
                recoverable_error(tool, failure).map(|result| (result, failure))
            }) {
                Some((result, failure)) => Ok(Outcome {
                    result,
                    error: Some(failure),
                }),
                None => Err(err),
            },
        }
    }
}

fn search_body(query: &str) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&json!({
        "q": query,
        "count": SEARCH_COUNT,
        "result_filter": ["web"],
    }))?)
}
fn secret(s: &Search) -> Result<String> {
    let value = String::from_utf8(read(&s.secret_file)?)?;
    let value = value.trim();
    validate_key(value)?;
    Ok(value.to_owned())
}

fn validate_key(value: &str) -> Result<()> {
    ensure!(
        (1..=4096).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_graphic()),
        "Enter a search key of up to 4096 characters without spaces"
    );
    Ok(())
}

fn destination(raw: &str) -> Result<Url> {
    let url = Url::parse(raw)?;
    validate(&url)?;
    Ok(url)
}
fn validate(url: &Url) -> Result<()> {
    ensure!(
        url.scheme() == "https"
            && url.port_or_known_default() == Some(443)
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
            && url.as_str().len() <= 2048,
        "public HTTPS required"
    );
    // Require an absolute DNS name, never an IP literal or search-list name.
    let domain = url.domain().context("DNS hostname required")?;
    ensure!(
        domain.contains('.')
            && !domain.ends_with('.')
            && ![".local", ".internal", ".localhost", ".home.arpa", ".ts.net"]
                .iter()
                .any(|s| domain.ends_with(s)),
        "private hostname"
    );
    Ok(())
}
fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => !matches!(
            ip.octets(),
            [0 | 10 | 127 | 224..=255, ..]
                | [100, 64..=127, ..]
                | [169, 254, ..]
                | [172, 16..=31, ..]
                | [192, 0, 0 | 2, _]
                | [192, 88, 99, _]
                | [192, 168, ..]
                | [198, 18 | 19, ..]
                | [198, 51, 100, _]
                | [203, 0, 113, _]
                | [168, 63, 129, 16]
        ),
        IpAddr::V6(ip) => {
            let [a, b, ..] = ip.segments();
            (0x2000..=0x3fff).contains(&a)
                && a != 0x2002
                && !(a == 0x2001 && (b <= 0x1ff || b == 0xdb8))
                && !(a == 0x3fff && b < 0x1000)
        }
    }
}
async fn resolve(domain: &str) -> Result<SocketAddr> {
    let mut answers = tokio::net::lookup_host((format!("{domain}."), 443))
        .await
        .map_err(|_| Failure::Dns)?;
    let addr = answers.next().ok_or(Failure::Dns)?;
    if !(public(addr.ip()) && answers.all(|a| public(a.ip()))) {
        return Err(Failure::Destination.into());
    }
    Ok(addr)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContentType {
    Json,
    Plain,
    Markdown,
    Html,
}

struct Fetched {
    url: Url,
    content_type: ContentType,
    body: String,
}

enum Request<'a> {
    Page,
    Html,
    Submit(String),
    Search(&'a str, Vec<u8>),
}

// Return a bounded error observation for clean, definite HTTP responses on
// read-only web tools so the model can recover instead of locking the session.
fn recoverable_error(tool: &Tool, failure: Failure) -> Option<ToolResult> {
    match (tool, failure) {
        (Tool::WebSearch { .. }, Failure::HttpStatus(..)) => Some(ToolResult::UntrustedSearch {
            hits: vec![SearchHit {
                title: "web_search failed".into(),
                url: String::new(),
                excerpt: format!("web_search failed: {failure}"),
            }],
        }),
        (
            Tool::FetchPage { .. },
            Failure::HttpStatus(..)
            | Failure::UnsupportedType
            | Failure::EncodedResponse
            | Failure::ResponseTooLarge
            | Failure::InvalidResponse
            | Failure::Redirect,
        ) => Some(ToolResult::UntrustedPage {
            text: format!("fetch_page failed: {failure}"),
            truncated: false,
        }),
        _ => None,
    }
}

fn transport_failure(err: reqwest::Error) -> Failure {
    if err.is_timeout() {
        Failure::Timeout
    } else if err.is_connect() {
        Failure::Connect
    } else {
        Failure::Transport
    }
}

fn is_encoded(headers: &header::HeaderMap) -> bool {
    headers.get(header::CONTENT_ENCODING).is_some_and(|value| {
        !value
            .to_str()
            .is_ok_and(|s| s.trim().eq_ignore_ascii_case("identity"))
    })
}

fn content_mime(headers: &header::HeaderMap) -> Option<String> {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|s| {
            s.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
}

fn check_response(
    status: reqwest::StatusCode,
    headers: &header::HeaderMap,
    request: &Request<'_>,
) -> std::result::Result<ContentType, Failure> {
    if !status.is_success() {
        return Err(Failure::HttpStatus(status.as_u16(), None));
    }
    if is_encoded(headers) {
        return Err(Failure::EncodedResponse);
    }
    let mime = content_mime(headers).ok_or(Failure::UnsupportedType)?;
    match (request, mime.as_str()) {
        (Request::Search(..), "application/json") => Ok(ContentType::Json),
        (Request::Html, "text/html") => Ok(ContentType::Html),
        (Request::Page | Request::Submit(..), "text/plain") => Ok(ContentType::Plain),
        (Request::Page | Request::Submit(..), "text/markdown") => Ok(ContentType::Markdown),
        (Request::Page | Request::Submit(..), "text/html" | "application/xhtml+xml") => {
            Ok(ContentType::Html)
        }
        _ => Err(Failure::UnsupportedType),
    }
}

fn parse_search_error(data: &[u8]) -> Option<SearchError> {
    let root: Value = serde_json::from_slice(data).ok()?;
    let code = root.get("error")?.get("code")?.as_str()?;
    SearchError::from_code(code)
}

async fn read_search_error(
    response: &mut reqwest::Response,
    live: &impl Fn() -> bool,
) -> std::result::Result<Option<SearchError>, Failure> {
    let mut data = Vec::new();
    while let Some(chunk) = match response.chunk().await {
        Ok(chunk) => chunk,
        Err(_) => return Ok(None),
    } {
        if !live() {
            return Err(Failure::Stopped);
        }
        if data
            .len()
            .checked_add(chunk.len())
            .is_none_or(|len| len > MAX_ERROR_BYTES)
        {
            return Ok(None);
        }
        data.extend_from_slice(&chunk);
    }
    Ok(parse_search_error(&data))
}

fn build_request(
    client: &reqwest::Client,
    url: Url,
    request: &Request<'_>,
) -> std::result::Result<reqwest::Request, Failure> {
    let builder = match request {
        Request::Search(key, body) => {
            let mut token = header::HeaderValue::from_str(key).map_err(|_| Failure::Credential)?;
            token.set_sensitive(true);
            client
                .post(url)
                .header("X-Subscription-Token", token)
                .header(header::ACCEPT, "application/json")
                .header(header::CONTENT_TYPE, "application/json")
                .body(body.clone())
        }
        Request::Submit(body) => client
            .post(url)
            .header(header::ACCEPT, PAGE_ACCEPT)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(body.clone()),
        Request::Html => client.get(url).header(header::ACCEPT, "text/html"),
        Request::Page => client.get(url).header(header::ACCEPT, PAGE_ACCEPT),
    };
    builder
        .header(header::USER_AGENT, USER_AGENT)
        .header(header::ACCEPT_ENCODING, "identity")
        .build()
        .map_err(|_| Failure::Transport)
}

fn append_chunk(
    data: &mut Vec<u8>,
    chunk: &[u8],
    live: &impl Fn() -> bool,
) -> std::result::Result<(), Failure> {
    if !live() {
        return Err(Failure::Stopped);
    }
    if data
        .len()
        .checked_add(chunk.len())
        .is_none_or(|len| len > MAX_RESPONSE_BYTES)
    {
        return Err(Failure::ResponseTooLarge);
    }
    data.extend_from_slice(chunk);
    Ok(())
}

async fn fetch(mut url: Url, request: Request<'_>, live: &impl Fn() -> bool) -> Result<Fetched> {
    for hop in 0..=3 {
        validate(&url).map_err(|_| Failure::Destination)?;
        if !live() {
            return Err(Failure::Stopped.into());
        }
        let domain = url.domain().ok_or(Failure::Destination)?;
        let addr = resolve(domain).await?;
        // Fresh client with a single approved address per hop. No ambient
        // proxy, cookie jar, redirects, pooled connection or automatic retry.
        let client = reqwest::Client::builder()
            .no_proxy()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .resolve(domain, addr)
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|_| Failure::Transport)?;
        let req = build_request(&client, url.clone(), &request)?;
        if !public(addr.ip()) {
            return Err(Failure::Destination.into());
        }
        if !live() {
            return Err(Failure::Stopped.into());
        }
        let mut response = client.execute(req).await.map_err(transport_failure)?;
        if response.remote_addr() != Some(addr) {
            return Err(Failure::Destination.into());
        }
        if response.status().is_redirection() {
            if !(hop < 3 && matches!(request, Request::Page)) {
                return Err(Failure::Redirect.into());
            }
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or(Failure::Redirect)?;
            url = url.join(location).map_err(|_| Failure::Redirect)?;
            continue;
        }
        if !response.status().is_success() {
            let status = response.status().as_u16();
            let search_error = if matches!(request, Request::Search(..))
                && !is_encoded(response.headers())
                && matches!(
                    content_mime(response.headers()).as_deref(),
                    Some("application/json" | "application/problem+json")
                ) {
                read_search_error(&mut response, live).await?
            } else {
                None
            };
            return Err(Failure::HttpStatus(status, search_error).into());
        }
        let content_type = check_response(response.status(), response.headers(), &request)?;
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport_failure)? {
            append_chunk(&mut data, &chunk, live)?;
        }
        let body = String::from_utf8(data).map_err(|_| Failure::InvalidResponse)?;
        return Ok(Fetched {
            url,
            content_type,
            body,
        });
    }
    Err(Failure::Redirect.into())
}

fn search_hits(data: &str) -> Result<ToolResult> {
    let root: Value = serde_json::from_str(data).map_err(|_| Failure::InvalidResponse)?;
    let obj = root.as_object().ok_or(Failure::InvalidResponse)?;
    let results = match obj.get("web") {
        None | Some(Value::Null) => None,
        Some(Value::Object(web)) => match web.get("results") {
            None | Some(Value::Null) => None,
            Some(Value::Array(items)) => Some(items),
            Some(_) => return Err(Failure::InvalidResponse.into()),
        },
        Some(_) => return Err(Failure::InvalidResponse.into()),
    };
    let mut hits = Vec::new();
    for hit in results.into_iter().flatten() {
        let Some(url) = hit.get("url").and_then(Value::as_str) else {
            continue;
        };
        if destination(url).is_err() || url.len() > 384 {
            continue;
        }
        let mut title = hit
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let mut excerpt = hit
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        title.truncate(title.floor_char_boundary(128));
        excerpt.truncate(excerpt.floor_char_boundary(320));
        hits.push(SearchHit {
            title,
            url: url.to_owned(),
            excerpt,
        });
        if serde_json::to_vec(&hits)?.len() > MAX_PREVIEW - 64 {
            hits.pop();
        }
        if hits.len() == 5 {
            break;
        }
    }
    Ok(ToolResult::UntrustedSearch { hits })
}
fn render_page(fetched: &Fetched) -> Result<ToolResult> {
    match fetched.content_type {
        ContentType::Html => page(&html::extract(&fetched.body, Some(fetched.url.as_str()))),
        ContentType::Plain | ContentType::Markdown | ContentType::Json => page(&fetched.body),
    }
}

fn page(data: &str) -> Result<ToolResult> {
    let mut end = data.floor_char_boundary(data.len().min(MAX_PREVIEW - 80));
    while serde_json::to_vec(&data[..end])?.len() > MAX_PREVIEW - 80 {
        end = data.floor_char_boundary(end * 9 / 10);
    }
    Ok(ToolResult::UntrustedPage {
        text: data[..end].into(),
        truncated: end < data.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_keys_are_private_replaceable_and_never_retargeted() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = &temp.path().canonicalize()?;
        let mut db = state::init(dir)?;
        let base = Web::default();
        let change = |v| serde_json::from_value::<Change>(v).unwrap();
        base.change(
            dir,
            &mut db,
            change(json!({"key":"fixture-one","pages":true})),
        )?;
        let first = base.configured(dir, &db, true)?;
        let search = first.search.as_ref().unwrap();
        assert_eq!(search.endpoint, brave());
        assert_eq!(secret(search)?, "fixture-one");
        assert!(first.enabled("fetch_page") && !first.enabled("browser"));
        assert!(!base.configured(dir, &db, false)?.enabled("web_search"));
        let public = base.describe(dir, &db)?;
        assert_eq!(public["search"], "brave");
        assert!(!public.to_string().contains("fixture-one"));
        assert!(
            !public
                .to_string()
                .contains(&Managed::load(&db)?.key.unwrap().to_string())
        );
        assert!(
            serde_json::from_value::<Change>(json!({"endpoint":"https://example.org"})).is_err()
        );
        for value in [
            json!({"key":"bad key"}),
            json!({"key":""}),
            json!({"key":"x","remove_key":true}),
        ] {
            assert!(base.change(dir, &mut db, change(value)).is_err());
        }
        assert!(first.current(&db, "web_search")?);
        base.change(dir, &mut db, change(json!({"key":"fixture-two"})))?;
        assert!(!first.current(&db, "web_search")? && first.current(&db, "fetch_page")?);
        assert!(!search.secret_file.exists());
        let second = base.configured(dir, &db, true)?;
        let path = &second.search.as_ref().unwrap().secret_file;
        assert_eq!(read(path)?, b"fixture-two");
        base.change(
            dir,
            &mut db,
            change(json!({"remove_key":true,"pages":false})),
        )?;
        assert!(!path.exists());
        assert!(!second.current(&db, "fetch_page")?);
        assert!(!base.configured(dir, &db, true)?.enabled("web_search"));
        Ok(())
    }

    #[test]
    fn search_is_reviewed_and_yields_bounded_public_sources() -> Result<()> {
        let search = Tool::WebSearch {
            query: "example".into(),
        };
        assert!(Web::default().review(&search).is_err());
        let web: Web = serde_json::from_value(serde_json::json!({
            "search":{"name":"brave","secret_file":"unused"}
        }))?;
        let review = web.review(&search)?;
        assert!(review.detail.contains(&brave()));
        assert!(!web.enabled("fetch_page"));
        assert!(
            web.review(&Tool::WebSearch {
                query: "x ".repeat(76) + "y"
            })
            .is_err()
        );
        let mut results = vec![
            serde_json::json!({"title":"local","url":"https://127.0.0.1/"}),
            serde_json::json!({"title":"unencrypted","url":"http://example.org/"}),
        ];
        for i in 0..10 {
            results.push(serde_json::json!({
                "title":"Example","url":format!("https://example.org/{i}"),"description":"ü".repeat(201)
            }));
        }
        let result = search_hits(&serde_json::json!({"web":{"results":results}}).to_string())?;
        assert!(serde_json::to_vec(&result)?.len() <= MAX_PREVIEW);
        let ToolResult::UntrustedSearch { hits } = result else {
            panic!("expected search hits")
        };
        assert!((1..=5).contains(&hits.len()));
        assert_eq!(hits[0].url, "https://example.org/0");
        assert_eq!(hits[0].excerpt.len(), 320);
        Ok(())
    }

    #[test]
    fn search_request_uses_web_filter_and_tolerates_nullable_fields() -> Result<()> {
        let body: Value = serde_json::from_slice(&search_body("Ukraine war")?)?;
        assert_eq!(
            body,
            json!({
                "q": "Ukraine war",
                "count": 8,
                "result_filter": ["web"],
            })
        );

        for empty in [
            json!({}),
            json!({"web": null}),
            json!({"web": {}}),
            json!({"web": {"results": null}}),
        ] {
            let ToolResult::UntrustedSearch { hits } = search_hits(&empty.to_string())? else {
                panic!("expected search hits");
            };
            assert!(hits.is_empty());
        }

        let mixed = json!({
            "web": {
                "results": [
                    null,
                    "unexpected",
                    {"title": "Missing URL"},
                    {"title": "Null URL", "url": null},
                    {"title": null, "url": "https://example.org/untitled", "description": null},
                    {"title": "Valid", "url": "https://example.org/valid", "description": "Summary"}
                ]
            }
        });
        let ToolResult::UntrustedSearch { hits } = search_hits(&mixed.to_string())? else {
            panic!("expected search hits");
        };
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "");
        assert_eq!(hits[0].url, "https://example.org/untitled");
        assert_eq!(hits[0].excerpt, "");
        assert_eq!(hits[1].title, "Valid");
        assert_eq!(hits[1].url, "https://example.org/valid");
        assert_eq!(hits[1].excerpt, "Summary");

        for invalid in [
            "not json",
            "[1,2,3]",
            r#"{"web":[]}"#,
            r#"{"web":{"results":{}}}"#,
        ] {
            let err = search_hits(invalid).unwrap_err();
            assert_eq!(
                err.downcast_ref::<Failure>(),
                Some(&Failure::InvalidResponse)
            );
        }
        Ok(())
    }

    #[test]
    fn response_checks_and_4mib_ceiling_report_sanitized_failures() -> Result<()> {
        let search = Request::Search("key", Vec::new());

        let mut ok_headers = header::HeaderMap::new();
        ok_headers.insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("application/json; charset=utf-8"),
        );
        assert_eq!(
            check_response(reqwest::StatusCode::OK, &ok_headers, &search),
            Ok(ContentType::Json)
        );

        let mut page_headers = header::HeaderMap::new();
        page_headers.insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("text/html; charset=utf-8"),
        );
        page_headers.insert(
            header::CONTENT_ENCODING,
            header::HeaderValue::from_static("identity"),
        );
        assert_eq!(
            check_response(reqwest::StatusCode::OK, &page_headers, &Request::Page),
            Ok(ContentType::Html)
        );
        page_headers.insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("text/markdown; charset=utf-8"),
        );
        assert_eq!(
            check_response(reqwest::StatusCode::OK, &page_headers, &Request::Page),
            Ok(ContentType::Markdown)
        );

        // Non-2xx status is reported even when Content-Type is absent.
        let empty = header::HeaderMap::new();
        assert_eq!(
            check_response(reqwest::StatusCode::TOO_MANY_REQUESTS, &empty, &search),
            Err(Failure::HttpStatus(429, None))
        );
        assert_eq!(Failure::HttpStatus(429, None).code(), "http_429");
        assert_eq!(
            Failure::HttpStatus(429, None).to_string(),
            "HTTP 429 rate limited"
        );
        assert_eq!(
            check_response(reqwest::StatusCode::UNAUTHORIZED, &empty, &search),
            Err(Failure::HttpStatus(401, None))
        );
        assert_eq!(
            Failure::HttpStatus(401, None).to_string(),
            "HTTP 401 unauthorized"
        );
        assert_eq!(
            check_response(reqwest::StatusCode::FORBIDDEN, &empty, &Request::Page),
            Err(Failure::HttpStatus(403, None))
        );
        assert_eq!(
            Failure::HttpStatus(403, None).to_string(),
            "HTTP 403 forbidden"
        );
        assert_eq!(
            Failure::HttpStatus(404, None).to_string(),
            "HTTP 404 not found"
        );

        let mut encoded = ok_headers.clone();
        encoded.insert(
            header::CONTENT_ENCODING,
            header::HeaderValue::from_static("gzip"),
        );
        assert_eq!(
            check_response(reqwest::StatusCode::OK, &encoded, &search),
            Err(Failure::EncodedResponse)
        );
        assert_eq!(
            check_response(reqwest::StatusCode::OK, &empty, &search),
            Err(Failure::UnsupportedType)
        );

        let mut buf = Vec::new();
        let chunk = vec![b'a'; 256 * 1024];
        for _ in 0..16 {
            assert_eq!(append_chunk(&mut buf, &chunk, &|| true), Ok(()));
        }
        assert_eq!(buf.len(), MAX_RESPONSE_BYTES);
        assert_eq!(
            append_chunk(&mut buf, b"x", &|| true),
            Err(Failure::ResponseTooLarge)
        );
        assert_eq!(
            append_chunk(&mut Vec::new(), b"x", &|| false),
            Err(Failure::Stopped)
        );
        Ok(())
    }

    #[test]
    fn outbound_requests_include_user_agent_and_identity_encoding() -> Result<()> {
        let client = reqwest::Client::builder().no_proxy().build()?;
        let url = Url::parse("https://en.wikipedia.org/wiki/Rust")?;
        let page_req = build_request(&client, url.clone(), &Request::Page)?;
        assert_eq!(
            page_req.headers().get(header::USER_AGENT).unwrap(),
            USER_AGENT
        );
        assert_eq!(page_req.headers().get(header::ACCEPT).unwrap(), PAGE_ACCEPT);
        assert_eq!(
            page_req.headers().get(header::ACCEPT_ENCODING).unwrap(),
            "identity"
        );

        let search_req = build_request(
            &client,
            Url::parse(&brave())?,
            &Request::Search("secret-key", search_body("rust")?),
        )?;
        assert_eq!(
            search_req.headers().get(header::USER_AGENT).unwrap(),
            USER_AGENT
        );
        assert_eq!(
            search_req.headers().get(header::ACCEPT).unwrap(),
            "application/json"
        );
        assert!(
            search_req
                .headers()
                .get("X-Subscription-Token")
                .unwrap()
                .is_sensitive()
        );
        Ok(())
    }

    #[test]
    fn brave_error_codes_map_only_closed_vocabulary() {
        for (raw, expected, code_str, display) in [
            (
                r#"{"type":"ErrorResponse","error":{"code":"RATE_LIMITED","detail":"too fast"}}"#,
                Some(SearchError::RateLimited),
                "http_429_rate_limited",
                "HTTP 429 rate limited (RATE_LIMITED)",
            ),
            (
                r#"{"type":"ErrorResponse","error":{"code":"CREDIT_EXHAUSTED","detail":"no funds"}}"#,
                Some(SearchError::CreditExhausted),
                "http_402_credit_exhausted",
                "HTTP 402 credits exhausted (CREDIT_EXHAUSTED)",
            ),
            (
                r#"{"type":"ErrorResponse","error":{"code":"API_KEY_NOT_GRANTED","detail":"secret"}}"#,
                Some(SearchError::ApiKeyNotGranted),
                "http_403_api_key_not_granted",
                "HTTP 403 API key not granted (API_KEY_NOT_GRANTED)",
            ),
            (
                r#"{"type":"ErrorResponse","error":{"code":"SUBSCRIPTION_TOKEN_INVALID"}}"#,
                Some(SearchError::TokenInvalid),
                "http_422_subscription_token_invalid",
                "HTTP 422 invalid search API key (SUBSCRIPTION_TOKEN_INVALID)",
            ),
        ] {
            let parsed = parse_search_error(raw.as_bytes());
            assert_eq!(parsed, expected);
            let status = match expected.unwrap() {
                SearchError::RateLimited => 429,
                SearchError::CreditExhausted => 402,
                SearchError::ApiKeyNotGranted => 403,
                SearchError::TokenInvalid => 422,
                _ => unreachable!(),
            };
            let failure = Failure::HttpStatus(status, parsed);
            assert_eq!(failure.code(), code_str);
            assert_eq!(failure.to_string(), display);
        }

        // Unknown codes and malformed payloads never leak into diagnostics.
        assert_eq!(
            parse_search_error(br#"{"error":{"code":"SECRET_LEAK","detail":"raw"}}"#),
            None
        );
        assert_eq!(parse_search_error(b"not json"), None);
    }

    #[test]
    fn clean_http_errors_recover_for_fetch_and_search_but_not_browser() -> Result<()> {
        let fetch_tool = Tool::FetchPage {
            url: "https://example.org/missing".into(),
        };
        let search_tool = Tool::WebSearch {
            query: "rust".into(),
        };
        let browser_tool = Tool::Browser {
            url: "https://example.org/form".into(),
            fields: vec![],
            submit: false,
        };

        let fetch_403 = recoverable_error(&fetch_tool, Failure::HttpStatus(403, None)).unwrap();
        assert!(fetch_403.matches(&fetch_tool));
        assert!(serde_json::to_vec(&fetch_403)?.len() <= MAX_PREVIEW);
        assert_eq!(
            fetch_403,
            ToolResult::UntrustedPage {
                text: "fetch_page failed: HTTP 403 forbidden".into(),
                truncated: false,
            }
        );

        let fetch_pdf = recoverable_error(&fetch_tool, Failure::UnsupportedType).unwrap();
        assert_eq!(
            fetch_pdf,
            ToolResult::UntrustedPage {
                text: "fetch_page failed: unsupported content type".into(),
                truncated: false,
            }
        );

        let search_429 = recoverable_error(
            &search_tool,
            Failure::HttpStatus(429, Some(SearchError::RateLimited)),
        )
        .unwrap();
        assert!(search_429.matches(&search_tool));
        assert!(serde_json::to_vec(&search_429)?.len() <= MAX_PREVIEW);
        let ToolResult::UntrustedSearch { hits } = search_429 else {
            panic!("expected untrusted search error");
        };
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "web_search failed");
        assert!(hits[0].url.is_empty());
        assert!(hits[0].excerpt.contains("RATE_LIMITED"));

        // Network uncertainty, security refusals and browser actions remain fatal.
        for fatal in [
            Failure::Timeout,
            Failure::Connect,
            Failure::Destination,
            Failure::CredentialEcho,
            Failure::Stopped,
        ] {
            assert!(recoverable_error(&fetch_tool, fatal).is_none());
            assert!(recoverable_error(&search_tool, fatal).is_none());
        }
        assert!(recoverable_error(&search_tool, Failure::UnsupportedType).is_none());
        assert!(recoverable_error(&browser_tool, Failure::HttpStatus(403, None)).is_none());

        // Recoverable results resolve disclosure actions so the session stays writable.
        let mut history = crate::agent::History::default();
        let session = crate::protocol::SessionId::random();
        let run = crate::protocol::RunId::random();
        let mut seq = 0u64;
        let mut push = |kind| {
            seq += 1;
            history.observe(&crate::protocol::Event {
                session,
                run,
                sequence: seq,
                kind,
            });
        };
        push(crate::protocol::EventKind::User {
            request: crate::protocol::RequestId::random(),
            text: "Look up rust".into(),
        });
        for result in [
            recoverable_error(&fetch_tool, Failure::HttpStatus(403, None)).unwrap(),
            recoverable_error(
                &search_tool,
                Failure::HttpStatus(429, Some(SearchError::RateLimited)),
            )
            .unwrap(),
        ] {
            let call = crate::protocol::CallId::random();
            push(crate::protocol::EventKind::Action {
                call,
                effect: crate::protocol::Effect::Disclose,
            });
            push(crate::protocol::EventKind::ToolFinished { call, result });
        }
        assert!(!history.unresolved());
        Ok(())
    }

    #[test]
    fn render_page_extracts_html_and_preserves_plain_text() -> Result<()> {
        let html_fetched = Fetched {
            url: Url::parse("https://example.org/post")?,
            content_type: ContentType::Html,
            body: "<html><head><title>Post</title><script>bad()</script></head>\
                   <body><main><h1>Post</h1><p>Readable body paragraph.</p></main></body></html>"
                .into(),
        };
        let ToolResult::UntrustedPage { text, truncated } = render_page(&html_fetched)? else {
            panic!("expected page");
        };
        assert!(!truncated);
        assert!(text.contains("# Post"));
        assert!(text.contains("Readable body paragraph."));
        assert!(!text.contains("<html>") && !text.contains("bad()"));

        let plain_fetched = Fetched {
            url: Url::parse("https://example.org/notes.txt")?,
            content_type: ContentType::Plain,
            body: "plain <text> preserved".into(),
        };
        let ToolResult::UntrustedPage { text, truncated } = render_page(&plain_fetched)? else {
            panic!("expected page");
        };
        assert!(!truncated);
        assert_eq!(text, "plain <text> preserved");
        Ok(())
    }
}
