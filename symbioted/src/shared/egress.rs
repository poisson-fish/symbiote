//! Gateway-only disclosure. No DNS, provider access or browser launch during review.
use super::*;
use crate::protocol::{MAX_PREVIEW, SearchHit};
use reqwest::{Url, header};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::{
    net::{IpAddr, SocketAddr},
    time::Instant,
};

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
    ) -> Result<ToolResult> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let deadline = deadline.min(Instant::now() + Duration::from_secs(20));
        let live = || Instant::now() < deadline && allowed();
        let result = runtime.block_on(async {
            let future = async {
                match tool {
                    Tool::WebSearch { query } => {
                        let s = self.search.as_ref().context("no search")?;
                        let key = secret(s)?;
                        let body = serde_json::to_vec(&serde_json::json!({"q":query}))?;
                        let data = fetch(
                            destination(&s.endpoint)?,
                            Request::Search(&key, body),
                            &live,
                        )
                        .await?;
                        ensure!(!data.contains(&key), "credential echoed");
                        let result = search_hits(&data)?;
                        ensure!(
                            !serde_json::to_string(&result)?.contains(&key),
                            "credential echoed"
                        );
                        Ok(result)
                    }
                    Tool::FetchPage { url } => {
                        page(&fetch(destination(url)?, Request::Page, &live).await?)
                    }
                    Tool::Browser {
                        url,
                        fields,
                        submit,
                    } => {
                        let url = destination(url)?;
                        let html = fetch(url.clone(), Request::Html, &live).await?;
                        let text = super::browser::inspect(&html, tool, &live)?;
                        if *submit {
                            let form = serde_urlencoded::to_string(
                                fields
                                    .iter()
                                    .map(|f| (&f.name, &f.value))
                                    .collect::<Vec<_>>(),
                            )?;
                            page(&fetch(url, Request::Submit(form), &live).await?)
                        } else {
                            page(&text)
                        }
                    }
                    _ => bail!("not a web action"),
                }
            };
            tokio::pin!(future);
            loop {
                ensure!(live(), "stopped");
                if let Ok(r) = tokio::time::timeout(Duration::from_millis(50), &mut future).await {
                    return r;
                }
            }
        });
        runtime.shutdown_background();
        result
    }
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
    let mut answers = tokio::net::lookup_host((format!("{domain}."), 443)).await?;
    let addr = answers.next().context("no address")?;
    ensure!(
        public(addr.ip()) && answers.all(|a| public(a.ip())),
        "non-public address"
    );
    Ok(addr)
}

enum Request<'a> {
    Page,
    Html,
    Submit(String),
    Search(&'a str, Vec<u8>),
}

async fn fetch(mut url: Url, request: Request<'_>, live: &impl Fn() -> bool) -> Result<String> {
    for hop in 0..=3 {
        validate(&url)?;
        ensure!(live(), "stopped");
        let domain = url.domain().context("no domain")?;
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
            .build()?;
        let req = match &request {
            Request::Search(key, body) => {
                let mut token = header::HeaderValue::from_str(key)?;
                token.set_sensitive(true);
                client
                    .post(url.clone())
                    .header("X-Subscription-Token", token)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(body.clone())
            }
            Request::Submit(body) => client
                .post(url.clone())
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(body.clone()),
            _ => client.get(url.clone()),
        };
        ensure!(public(addr.ip()) && live(), "connection denied");
        let mut response = req.send().await?;
        ensure!(response.remote_addr() == Some(addr), "unexpected peer");
        if response.status().is_redirection() {
            ensure!(
                hop < 3 && matches!(request, Request::Page),
                "redirect refused"
            );
            url = url.join(
                response
                    .headers()
                    .get(header::LOCATION)
                    .context("no location")?
                    .to_str()?,
            )?;
            continue;
        }
        let mime = response
            .headers()
            .get(header::CONTENT_TYPE)
            .context("missing type")?
            .to_str()?
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        ensure!(
            response.status().is_success()
                && !response.headers().contains_key(header::CONTENT_ENCODING)
                && match request {
                    Request::Search(..) => mime == "application/json",
                    Request::Html => mime == "text/html",
                    _ => matches!(mime.as_str(), "text/plain" | "text/html"),
                },
            "unsupported response"
        );
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                data.len() + chunk.len() <= 128 * 1024 && live(),
                "response limit"
            );
            data.extend_from_slice(&chunk);
        }
        return Ok(String::from_utf8(data)?);
    }
    bail!("redirect limit")
}

fn search_hits(data: &str) -> Result<ToolResult> {
    #[derive(Deserialize)]
    struct Response {
        web: Option<Results>,
    }
    #[derive(Deserialize)]
    struct Results {
        results: Vec<Hit>,
    }
    #[derive(Deserialize)]
    struct Hit {
        title: String,
        url: String,
        description: Option<String>,
    }
    let mut hits = Vec::new();
    let response = serde_json::from_str::<Response>(data)?;
    for hit in response.web.into_iter().flat_map(|web| web.results) {
        let mut item = SearchHit {
            title: hit.title,
            url: hit.url,
            excerpt: hit.description.unwrap_or_default(),
        };
        if destination(&item.url).is_err() || item.url.len() > 384 {
            continue;
        }
        item.title.truncate(item.title.floor_char_boundary(128));
        item.excerpt.truncate(item.excerpt.floor_char_boundary(320));
        hits.push(item);
        if serde_json::to_vec(&hits)?.len() > MAX_PREVIEW - 64 {
            hits.pop();
        }
        if hits.len() == 5 {
            break;
        }
    }
    Ok(ToolResult::UntrustedSearch { hits })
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
}
