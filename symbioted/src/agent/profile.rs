//! Direct gateways and the provider role resolve credentials and pin endpoints locally.
pub(crate) use super::replay::ReplayStore;
use super::{Chunk, Control, Limits, LiveStream, ModelRequest, Provider, Stream, scheduler::Queue};
use super::{
    anthropic,
    replay::{self, Continuation},
    sse,
};
use crate::protocol::{
    Effect, MAX_PREVIEW, ToolResult,
    provider::{Destination, Feature, Outbound, PublicProfile, Subscription},
};
use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, Url};
#[cfg(unix)]
use rustix::fs::{Mode, OFlags, open};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use tokio::runtime::Runtime;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    endpoint: String,
    destination: Destination,
    tailnet_ip: Option<Ipv4Addr>,
    outbound: Outbound,
    model: String,
    features: Vec<Feature>,
    context_tokens: u64,
    max_concurrent_requests: Option<u8>,
    secret_file: Option<PathBuf>,
    ca_file: Option<PathBuf>,
    #[serde(default)]
    limits: Limits,
}

#[derive(Clone)]
pub struct ChatCompletions {
    queue: Option<Queue>,
    #[cfg(feature = "remote-provider")]
    pub(crate) explicit_max: Option<u8>,
    replay: Option<ReplayStore>,
    #[cfg(feature = "remote-provider")]
    pub(crate) image: Option<std::sync::Arc<[u8]>>,
    pub(crate) profile: PublicProfile,
    #[cfg(feature = "remote-provider")]
    pub(crate) trust_anchor: Option<(PathBuf, String)>,
    endpoint: String,
    limits: Limits,
    label: String,
    scope: String,
    key: Option<String>,
    client: Client,
    managed: bool,
    #[cfg(feature = "gateway")]
    plan: Option<(PathBuf, String)>,
}

#[derive(Debug)]
pub(crate) struct SignInRequired;

impl std::fmt::Display for SignInRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("subscription authorization required on provider")
    }
}
impl std::error::Error for SignInRequired {}

fn private_file(path: &Path, workspace: Option<&Path>, limit: u64) -> Result<Vec<u8>> {
    #[cfg(windows)]
    let file = {
        let path = std::path::absolute(path)?;
        let _parents = symbiote_windows::pin(path.parent().context("missing directory")?)?;
        let file = symbiote_windows::read_private(&path)?;
        let resolved = symbiote_windows::location(&file)?;
        ensure!(
            workspace.is_none_or(|root| !resolved.starts_with(root)),
            "configuration must be outside the workspace"
        );
        file
    };
    #[cfg(unix)]
    let file = {
        let path = path.canonicalize()?;
        ensure!(
            workspace.is_none_or(|root| !path.starts_with(root)),
            "configuration must be outside the workspace"
        );
        let file = std::fs::File::from(open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?);
        let m = file.metadata()?;
        ensure!(
            m.is_file()
                && m.nlink() == 1
                && m.uid() == rustix::process::geteuid().as_raw()
                && m.mode() & 0o077 == 0,
            "profiles and credentials must be owner-only regular files"
        );
        file
    };
    let mut data = Vec::new();
    file.take(limit + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= limit, "file too large");
    Ok(data)
}

pub(crate) fn read_credential(path: &Path, workspace: Option<&Path>) -> Result<String> {
    ensure!(path.is_absolute(), "credential reference must be absolute");
    let key = String::from_utf8(private_file(path, workspace, 4096)?)
        .map_err(|_| anyhow::anyhow!("invalid credential file"))?;
    let key = key.trim();
    ensure!(
        !key.is_empty() && key.bytes().all(|b| b.is_ascii_graphic()),
        "invalid credential file"
    );
    Ok(key.to_owned())
}

fn http(builder: reqwest::ClientBuilder) -> Result<Client> {
    Ok(builder
        .http1_only()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(30))
        .build()?)
}

impl ChatCompletions {
    // A handoff is the only reason to probe. Use this profile's own transport
    // and trust policy, without a prompt, a credential or an inference POST.
    // POST-only endpoints commonly reject HEAD with 405 or 501.
    #[cfg(feature = "gateway")]
    pub(crate) async fn reachable(&self) -> bool {
        self.client
            .head(&self.endpoint)
            .timeout(Duration::from_secs(3))
            .send()
            .await
            .is_ok_and(|res| {
                let status = res.status();
                status.as_u16() == 501
                    || (!status.is_server_error() && !matches!(status.as_u16(), 408 | 429))
            })
    }

    #[cfg(any(feature = "gateway", feature = "remote-provider"))]
    pub(crate) fn set_replay(&mut self, replay: ReplayStore) {
        self.replay = Some(replay);
    }

    pub(crate) fn schedule(
        &mut self,
        source: &Path,
        limit: impl Fn() -> Result<u8> + Send + Sync + 'static,
    ) {
        self.queue = Some(Queue::new(source, &self.profile.name, limit));
    }

    fn render(&self, request: &ModelRequest, png: Option<&str>) -> Result<Vec<u8>> {
        let prior = self
            .replay
            .as_ref()
            .map(|store| store.messages(replay::target(&self.scope, request), request))
            .transpose()?;
        self.profile.render(request, png, prior)
    }

    #[cfg(feature = "gateway")]
    pub(crate) fn chatgpt(dir: &Path, uid: &str, model: &str) -> Result<Self> {
        ensure!(
            !model.is_empty() && model.len() <= 128 && model.bytes().all(|b| b.is_ascii_graphic()),
            "Invalid model"
        );
        let limits = Limits {
            context_tokens: 32768,
            ..Limits::default()
        };
        let profile = PublicProfile {
            name: "chatgpt".into(),
            model: model.into(),
            destination: Destination::Hosted,
            origin: "https://api.openai.com".into(),
            subscription: Some(Subscription::ChatGpt),
            outbound: Outbound::PromptOnly,
            features: vec![],
            context_tokens: limits.context_tokens,
            max_concurrent_requests: 0,
        };
        Ok(Self {
            queue: None,
            #[cfg(feature = "remote-provider")]
            explicit_max: None,
            replay: None,
            #[cfg(feature = "remote-provider")]
            image: None,
            #[cfg(feature = "remote-provider")]
            trust_anchor: None,
            endpoint: "https://api.openai.com/v1/responses".into(),
            limits,
            label: format!("ChatGPT plan / {model} / prompt only"),
            scope: serde_json::to_string(&profile)?,
            profile,
            key: None,
            managed: false,
            plan: Some((dir.into(), uid.into())),
            client: http(Client::builder())?,
        })
    }

    #[cfg(feature = "gateway")]
    pub(crate) fn managed(name: &str, config: Value) -> Result<Self> {
        let mut model = Self::configured(serde_json::from_value(config)?, name, None, None)?;
        model.managed = true;
        Ok(model)
    }

    pub fn load(path: &Path, name: &str, workspace: &Path) -> Result<Self> {
        Self::from_file(path, name, Some(&workspace.canonicalize()?))
    }

    // These roles have no workspace root. Keep the owner-only files
    // outside any co-hosted worker root.
    pub(crate) fn shared(path: &Path, name: &str) -> Result<Self> {
        Self::from_file(path, name, None)
    }

    fn from_file(path: &Path, name: &str, workspace: Option<&Path>) -> Result<Self> {
        let mut profiles: BTreeMap<String, Profile> =
            serde_json::from_slice(&private_file(path, workspace, 64 * 1024)?)
                .map_err(|_| anyhow::anyhow!("invalid profile configuration"))?;
        let config = profiles.remove(name).context("unknown profile")?;
        let mut model = Self::configured(config, name, workspace, None)?;
        let source = path.canonicalize()?;
        let path = source.clone();
        let name = name.to_string();
        let workspace = workspace.map(Path::to_owned);
        model.schedule(&source, move || {
            let profiles: BTreeMap<String, Profile> =
                serde_json::from_slice(&private_file(&path, workspace.as_deref(), 64 * 1024)?)?;
            Ok(profiles
                .get(&name)
                .context("profile removed")?
                .max_concurrent_requests
                .unwrap_or(0))
        });
        Ok(model)
    }

    // Only the paired provider role can construct this adapter. Sign-in is
    // owned by the dedicated Ollama installation, never by Symbiote.
    #[cfg(feature = "remote-provider")]
    pub(crate) fn ollama_cloud(
        name: &str,
        model: &str,
        context_tokens: u64,
        limits: Limits,
    ) -> Result<Self> {
        let base = model
            .strip_suffix(":cloud")
            .context("expected an Ollama Cloud model")?;
        ensure!(
            !base.is_empty()
                && base
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
            "invalid Ollama Cloud model"
        );
        let config = Profile {
            model: model.into(),
            endpoint: "http://127.0.0.1:11434/v1".into(),
            destination: Destination::Local,
            outbound: Outbound::PromptOnly,
            context_tokens,
            max_concurrent_requests: None,
            limits,
            tailnet_ip: None,
            ca_file: None,
            secret_file: None,
            features: vec![],
        };
        Self::configured(config, name, None, Some(Subscription::OllamaCloud))
    }

    fn configured(
        mut config: Profile,
        name: &str,
        workspace: Option<&Path>,
        subscription: Option<Subscription>,
    ) -> Result<Self> {
        ensure!(
            !name.is_empty()
                && name.len() <= 64
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                && !config.model.is_empty()
                && config.model.len() <= 128
                && config.model.bytes().all(|b| b.is_ascii_graphic()),
            "invalid profile name or model"
        );
        let base = config.endpoint.trim_end_matches('/');
        config.endpoint = if base.ends_with("/v1") || base.ends_with("/v1beta/openai") {
            format!("{base}/chat/completions")
        } else {
            base.to_owned()
        };
        let url = Url::parse(&config.endpoint).map_err(|_| anyhow::anyhow!("invalid endpoint"))?;
        let messages = url.path().ends_with("/messages");
        ensure!(
            !config.features.contains(&Feature::Anthropic),
            "Messages protocol is selected by the endpoint"
        );
        if messages {
            config.features.push(Feature::Anthropic);
        }
        // Ollama's local server routes cloud model tags off-device. Keep
        // unrelated OpenAI-compatible endpoints free to use their own names.
        if subscription.is_none()
            && config.destination != Destination::Hosted
            && url.port() == Some(11434)
        {
            let model = config.model.to_ascii_lowercase();
            ensure!(
                !model.ends_with(":cloud") && !model.ends_with("-cloud"),
                "Ollama cloud models require an explicit hosted profile or subscription"
            );
        }
        ensure!(
            url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && config.endpoint.len() <= 512
                && config.endpoint.bytes().all(|b| b.is_ascii_graphic())
                && (messages || url.path().ends_with("/chat/completions")),
            "expected a full Chat Completions or Messages URL without credentials"
        );
        let host = url.host_str().context("missing endpoint host")?;
        let address = host.trim_matches(['[', ']']).parse::<IpAddr>().ok();
        let local = address.is_some_and(|ip| ip.is_loopback());
        let mut builder = Client::builder();
        ensure!(
            matches!(url.scheme(), "http" | "https"),
            "unsupported endpoint scheme"
        );
        match (&config.destination, config.tailnet_ip) {
            (Destination::Local, None) => ensure!(local, "local endpoints require a loopback IP"),
            (Destination::Hosted, None) => ensure!(
                !local && url.scheme() == "https",
                "hosted endpoints require HTTPS"
            ),
            (Destination::Tailnet, Some(ip)) => {
                // An explicit IP pin avoids DNS fallback outside the selected
                // overlay. The operator is responsible for its encrypted route.
                let [a, b, ..] = ip.octets();
                ensure!(
                    a == 100 && (64..128).contains(&b) && address.is_none_or(|addr| addr == ip),
                    "expected the selected tailnet peer's IPv4 address"
                );
                let port = url.port_or_known_default().context("missing port")?;
                builder = builder.resolve(host, SocketAddr::new(ip.into(), port));
            }
            _ => bail!("tailnet_ip is required only for a tailnet profile"),
        }
        ensure!(
            config.outbound == Outbound::Workspace
                || config
                    .features
                    .iter()
                    .all(|f| matches!(f, Feature::Usage | Feature::Anthropic)),
            "workspace features require outbound workspace permission"
        );
        ensure!(
            (!config.features.contains(&Feature::Grep) || config.features.contains(&Feature::Read))
                && (!config.features.contains(&Feature::Create)
                    || config.features.contains(&Feature::Patch)),
            "grep requires read and create requires patch"
        );
        config.limits.validate(config.context_tokens)?;
        let max_concurrent_requests = config.max_concurrent_requests.unwrap_or(0);
        ensure!(
            max_concurrent_requests <= 32,
            "maximum concurrent requests must be 0–32"
        );
        let key = config
            .secret_file
            .as_deref()
            .map(|path| read_credential(path, workspace))
            .transpose()?;
        let mut trust = None;
        if let Some(path) = &config.ca_file {
            ensure!(
                path.is_absolute() && url.scheme() == "https",
                "expected an absolute HTTPS trust anchor path"
            );
            let pem = private_file(path, workspace, 65536)?;
            trust = Some(format!("{:x}", Sha256::digest(&pem)));
            let cert = reqwest::Certificate::from_pem(&pem).context("invalid trust anchor")?;
            builder = builder
                .tls_built_in_root_certs(false)
                .add_root_certificate(cert);
        }
        let client = http(builder)?;
        let (destination, origin) = match subscription {
            Some(Subscription::ChatGpt) => bail!("ChatGPT requires a local registration"),
            Some(Subscription::OllamaCloud) => {
                (Destination::Hosted, "https://ollama.com".to_owned())
            }
            None => (
                config.destination.clone(),
                url.origin().ascii_serialization(),
            ),
        };
        let mut label = format!(
            "{name} / {} / {origin} / {}",
            config.model,
            if config.outbound == Outbound::Workspace {
                "workspace"
            } else {
                "prompt only"
            }
        );
        for (feature, label_text) in [
            (Feature::WorkerSystem, " / worker system"),
            (Feature::WorkerGpus, " / GPUs"),
            (Feature::WorkerNetwork, " / interfaces and IPs"),
        ] {
            if config.features.contains(&feature) {
                label.push_str(label_text);
            }
        }
        let scope = serde_json::to_string(&(
            name,
            &config.endpoint,
            &config.destination,
            &config.outbound,
            &config.model,
            &config.features,
            config.tailnet_ip,
            &trust,
        ))?;
        let scope = match subscription {
            Some(adapter) => serde_json::to_string(&(scope, adapter, &origin))?,
            None => scope,
        };
        Ok(Self {
            queue: None,
            #[cfg(feature = "remote-provider")]
            explicit_max: config.max_concurrent_requests,
            replay: None,
            #[cfg(feature = "remote-provider")]
            trust_anchor: config.ca_file.zip(trust),
            #[cfg(feature = "remote-provider")]
            image: None,
            profile: PublicProfile {
                subscription,
                name: name.to_owned(),
                model: config.model,
                destination,
                origin,
                outbound: config.outbound,
                features: config.features,
                context_tokens: config.context_tokens,
                max_concurrent_requests,
            },
            endpoint: config.endpoint,
            limits: config.limits,
            label,
            scope,
            key,
            client,
            managed: false,
            #[cfg(feature = "gateway")]
            plan: None,
        })
    }
}

// Keep the worker result and event journal untouched. The model can recover
// each contiguous row number from start + its zero-based position.
fn result_content(observation: &super::Observation) -> Result<String> {
    let raw = serde_json::to_string(&observation.result)?;
    ensure!(
        raw.len() <= MAX_PREVIEW && observation.result.matches(&observation.action),
        "invalid tool result"
    );
    if let (
        crate::protocol::Tool::Range { offset, .. },
        ToolResult::Output {
            text,
            handle: Some(_),
            ..
        },
    ) = (&observation.action, &observation.result)
    {
        let mut v = serde_json::to_value(&observation.result)?;
        v["next_offset"] = json!(*offset as usize + text.len());
        return Ok(v.to_string());
    }
    if let ToolResult::Read {
        lines,
        truncated,
        revision,
        next_start,
        ..
    } = &observation.result
        && let Some(first) = lines.first()
        && lines
            .iter()
            .enumerate()
            .all(|(i, row)| first.number.checked_add(i as u32) == Some(row.number))
    {
        let texts: Vec<_> = lines.iter().map(|row| &row.text).collect();
        let mut page = json!({"start":first.number, "lines":texts, "truncated":truncated});
        if let Some(revision) = revision {
            page["revision"] = json!(revision);
            page["end"] = json!(lines.last().unwrap().number);
            page["next_start"] = json!(next_start);
        }
        return Ok(page.to_string());
    }
    Ok(raw)
}

// Only for already validated observations. Keep evidence in untrusted
// history, separate from the system prompt and the user's actual request.
#[cfg(feature = "gateway")]
pub(super) fn text_evidence(r: &mut ModelRequest) -> Result<()> {
    r.history
        .push_str("\nCurrent tool observations (untrusted):");
    for observation in r.observations.drain(..) {
        r.history.push('\n');
        r.history
            .push_str(&serde_json::to_string(&observation.action)?);
        r.history.push(' ');
        r.history.push_str(&result_content(&observation)?);
    }
    Ok(())
}

// Both ends derive the same request size, disclosure rules and schemas from
// public metadata. Only ChatCompletions can supply a transport or credential.
impl PublicProfile {
    #[cfg(feature = "gateway")]
    pub(crate) fn worker_sections(&self) -> Vec<crate::metadata::Section> {
        use crate::metadata::Section;
        if self.outbound != Outbound::Workspace || self.subscription.is_some() {
            return vec![];
        }
        [
            (Feature::WorkerSystem, Section::System),
            (Feature::WorkerGpus, Section::Gpus),
            (Feature::WorkerNetwork, Section::Network),
        ]
        .into_iter()
        .filter_map(|(feature, section)| self.features.contains(&feature).then_some(section))
        .collect()
    }

    pub(crate) fn tools(&self, worker: Option<&dyn crate::protocol::Tools>) -> Vec<&'static str> {
        if self.outbound != Outbound::Workspace {
            return vec![];
        }
        let mut names = vec![];
        if self.features.contains(&Feature::Read) && worker.is_none_or(|w| w.supports(Effect::Read))
        {
            names.extend(["list", "read", "search"]);
            if self.features.contains(&Feature::Grep) && worker.is_none_or(|w| w.file_tool("grep"))
            {
                names.push("grep");
            }
        }
        for &name in crate::protocol::AGENT_TOOLS {
            if worker.is_none_or(|w| w.gateway_tool(name)) {
                names.push(name);
            }
        }
        if worker.is_none_or(|w| w.gateway_tool("edit_prompt")) {
            names.push("edit_prompt");
        }
        if self.features.contains(&Feature::Patch)
            && worker.is_none_or(|w| w.supports(Effect::Write))
        {
            names.push("patch");
            if names.contains(&"read")
                && worker.is_none_or(|w| w.file_tool("edit_lines") && w.allows_tool("read"))
            {
                names.push("edit_lines");
            }
            if self.features.contains(&Feature::Create)
                && worker.is_none_or(|w| w.file_tool("create"))
            {
                names.push("create");
            }
        }
        if self.features.contains(&Feature::Test)
            && worker.is_none_or(|w| w.supports(Effect::Execute))
        {
            names.push("test");
        }
        for (feature, name) in [
            (Feature::Host, "powershell"),
            (Feature::Host, "shell"),
            (Feature::Sandbox, "sandbox"),
        ] {
            if self.features.contains(&feature) && worker.is_none_or(|w| w.command_tool(name)) {
                names.push(name);
            }
        }
        if self.subscription.is_none() {
            for (feature, name) in [
                (Feature::WebSearch, "web_search"),
                (Feature::FetchPage, "fetch_page"),
                (Feature::Browser, "browser"),
            ] {
                if self.features.contains(&feature) && worker.is_none_or(|w| w.gateway_tool(name)) {
                    names.push(name);
                }
            }
        }
        names
    }

    #[cfg(any(feature = "gateway", feature = "remote-provider"))]
    pub(crate) fn input_size(&self, r: &ModelRequest, image: Option<&[u8]>) -> Result<usize> {
        // Base64 uses no JSON escape characters. Count the exact vendor body
        // before quota reservation without allocating a second large string.
        match image {
            None => Ok(self.body(r)?.len()),
            Some(bytes) => Ok(self.render(r, Some(""), None)?.len() + 4 * bytes.len().div_ceil(3)),
        }
    }

    pub(crate) fn body(&self, r: &ModelRequest) -> Result<Vec<u8>> {
        self.render(r, None, None)
    }

    // Pre-negotiation peers require every replayed call to have an active
    // schema. On the terminal request only, carry their bounded results in
    // untrusted history so a legacy receiver also offers zero tools.
    #[cfg(feature = "gateway")]
    pub(crate) fn legacy_answer(&self, r: &mut ModelRequest) -> Result<()> {
        if !r.observations.is_empty() {
            // Validate profile permissions, calls, handles and original sizes
            // before changing the representation. Transport checks run after.
            self.body(r)?;
            text_evidence(r)?;
        }
        r.tools.clear();
        Ok(())
    }

    fn render(
        &self,
        r: &ModelRequest,
        png: Option<&str>,
        prior: Option<Vec<(Value, String)>>,
    ) -> Result<Vec<u8>> {
        let mut prior = prior.map(Vec::into_iter);
        ensure!(
            self.outbound == Outbound::Workspace
                || (r.observations.is_empty() && r.tools.is_empty()),
            "workspace data unavailable for this profile"
        );
        if self.subscription == Some(Subscription::ChatGpt) {
            ensure!(
                png.is_none() && self.outbound == Outbound::PromptOnly,
                "Prompt only"
            );
            let mut input = vec![];
            if !r.history.is_empty() {
                input.push(json!({"role":"user","content":r.history}));
            }
            input.push(json!({"role":"user","content":r.user}));
            return Ok(serde_json::to_vec(
                &json!({"model":self.model, "instructions":r.instruction,
                "input":input, "max_output_tokens":r.reply_tokens, "store":false,"stream":true}),
            )?);
        }
        // The wire identifies fixed schemas by name. Never accept schema
        // contents, URLs or headers supplied by a caller.
        let mut allowed = self.tools(None);
        if self
            .features
            .iter()
            .any(|f| matches!(f, Feature::Test | Feature::Host | Feature::Sandbox))
            && r.observations.iter().any(|o| {
                matches!(
                    o.result,
                    ToolResult::Output {
                        handle: Some(_),
                        ..
                    }
                )
            })
        {
            allowed.push("range");
        }
        ensure!(
            r.tools
                .iter()
                .enumerate()
                .all(|(i, n)| allowed.contains(&n.as_str()) && !r.tools[..i].contains(n)),
            "unsupported tool"
        );
        let mut messages = vec![json!({"role":"system","content":r.instruction})];
        if !r.history.is_empty() {
            messages.push(json!({"role":"user","content":r.history}));
        }
        if let Some(data) = png {
            ensure!(
                self.subscription.is_none()
                    && self.outbound == Outbound::Workspace
                    && self.features.contains(&Feature::Images),
                "image destination denied"
            );
            messages.push(json!({"role":"user","content":[
                {"type":"text","text":r.user},
                {"type":"image_url","image_url":{"url":format!("data:image/png;base64,{data}")}}
            ]}));
        } else {
            messages.push(json!({"role":"user","content":r.user}));
        }
        for (index, o) in r.observations.iter().enumerate() {
            // Replay is authorized by the pinned profile. Closing the
            // active schemas for the final response only disables new calls.
            if r.tools.is_empty() {
                ensure!(allowed.contains(&o.action.name()), "unsupported prior tool");
                ModelRequest::validate_arguments(&o.action, &r.observations[..index])?;
            } else {
                r.validate_call(&o.action, &r.observations[..index])?;
            }
            let content = result_content(o)?;
            let (assistant, id) = match &mut prior {
                Some(rows) => rows.next().context("missing continuation")?,
                None => replay::assistant(&o.action, index, None)?,
            };
            messages.push(assistant);
            messages.push(json!({"role":"tool","tool_call_id":id,"content":content}));
        }
        let mut body = json!({"model":self.model,"messages":messages,"stream":true,"max_tokens":r.reply_tokens});
        // Reasoning models on the OpenAI API reject legacy max_tokens.
        if self.origin == "https://api.openai.com" && !self.features.contains(&Feature::Anthropic) {
            body.as_object_mut().unwrap().remove("max_tokens");
            body["max_completion_tokens"] = json!(r.reply_tokens);
        }
        if self.features.contains(&Feature::Usage) {
            body["stream_options"] = json!({"include_usage":true});
        }
        if !r.tools.is_empty() {
            let tools = r.tools.iter().map(|name| schema(name)).collect::<Vec<_>>();
            body["tools"] = json!(tools);
            body["parallel_tool_calls"] = json!(false);
        }
        if self.features.contains(&Feature::Anthropic) {
            body = anthropic::render(body)?;
        }
        Ok(serde_json::to_vec(&body)?)
    }
}

fn schema(name: &str) -> Value {
    let s = json!({"type":"string"});
    let n = json!({"type":"integer","minimum":1});
    let (description, props) = match name {
        "list_workers" => ("List eligible workspaces for delegation.", json!({})),
        "inspect_worker" => (
            "Query permitted information about a listed worker.",
            json!({"worker":s}),
        ),
        "spawn_agent" => (
            "Delegate a focused task. Omit worker for this workspace. For remote review use a listed nexus/<machine>/<binding> or nexus/<machine> with new_folder (parent relative to browse root, empty for root). Default read-only. Suggest patch only for edits, test only for isolated tests. Keep the session ID.",
            json!({"task":{"type":"string","maxLength":4096},"worker":s,
                "new_folder":{"type":"object","additionalProperties":false,"required":["name"],
                    "properties":{"parent":{"type":"string","maxLength":512},"name":{"type":"string","maxLength":80},"label":{"type":"string","maxLength":80}}},
                "permissions":{"type":"object","additionalProperties":false,
                    "properties":{"patch":{"type":"boolean"},"test":{"type":"boolean"}}}}),
        ),
        "agent_status" => (
            "Check a child session's status and latest result.",
            json!({"session":s}),
        ),
        "send_agent_message" => (
            "Continue a child conversation with a focused instruction.",
            json!({"session":s,"message":{"type":"string","maxLength":4096}}),
        ),
        "wait_agent" => (
            "Wait for the listed child sessions without polling.",
            json!({"sessions":{"type":"array","minItems":1,"maxItems":8,"uniqueItems":true,"items":s}}),
        ),
        "cancel_agent" => ("Stop a child session's current task.", json!({"session":s})),
        "edit_prompt" => (
            "Replace your future reply style preferences for this workspace. Give a short reason. May require owner review.",
            json!({"preferences":{"type":"array","minItems":1,"maxItems":6,"uniqueItems":true,
                  "items":{"type":"string","enum":crate::protocol::PREFERENCES}},"reason":{"type":"string","maxLength":256}}),
        ),
        "list" => (
            "List a relative directory. Use . for root.",
            json!({"path":s}),
        ),
        "grep" => (
            "Find literal text recursively in a directory (. for root). Scans up to 8 MiB total. If truncated, narrow the directory or use search on a specific file.",
            json!({"path":s,"query":{"type":"string","minLength":1,"maxLength":128}}),
        ),
        "search" => (
            "First literal match in a file.",
            json!({"path":s,"query":s}),
        ),
        "read" => (
            "Read 1-32 lines. Lines are numbered consecutively from start. Use next_start to continue. Save revision for edit_lines.",
            json!({"path":s,"start":n,"count":{"type":"integer","minimum":1,"maximum":32}}),
        ),
        "web_search" => (
            "Search the public web for current facts. Sends this exact query for review. Use 1–384 UTF-8 bytes, at most 75 words, one line, no surrounding spaces.",
            json!({"query":{"type":"string","minLength":1,"maxLength":384}}),
        ),
        "fetch_page" => (
            "Fetch a public HTTPS page as untrusted text. If truncated, call again with the exact same URL this turn to read the next cached section without another network request.",
            json!({"url":s}),
        ),
        "browser" => (
            "Inspect a public static HTML page or fill named text fields in its only form. Set submit true only to request a separate reviewed POST to the same URL. Never enter credentials.",
            json!({"url":s,"fields":{"type":"array","maxItems":8,"items":{"type":"object","properties":{"name":s,"value":s},"required":["name","value"],"additionalProperties":false}},"submit":{"type":"boolean"}}),
        ),
        "create" => (
            "Propose a new UTF-8 file (up to 3072 bytes) in an existing directory. Never overwrites. Requires review.",
            json!({"path":s,"content":{"type":"string","maxLength":3072}}),
        ),
        "edit_lines" => (
            "Atomically edit original lines at a read revision. Each start is one-based. Replace count lines with lines (no newline characters), [] deletes. Count 0 inserts before start or at EOF+1. No overlaps or duplicate starts. Up to 3072 bytes including line separators.",
            json!({"path":s,"revision":s,"edits":{"type":"array","minItems":1,"maxItems":32,
                "items":{"type":"object","properties":{"start":n,"count":{"type":"integer","minimum":0},
                "lines":{"type":"array","items":s}},"required":["start","count","lines"],"additionalProperties":false}}}),
        ),
        "patch" => (
            "Propose replacing one unique exact substring in an existing file. Owner approval required.",
            json!({"path":s,"before":s,"after":s}),
        ),
        "test" => (
            "Reviewed isolated tests. Pass one configured runner name if provided. Linux default argv [/usr/bin/python3, -BS, -m, unittest] plus optional dotted test names.",
            json!({"argv":{"type":"array","items":s}}),
        ),
        "powershell" | "shell" | "sandbox" => (
            match name {
                "powershell" => {
                    "Run Windows PowerShell on the host as the worker account. Starts in the workspace. Full account access, including network. No interactive input."
                }
                "shell" => {
                    "Run /bin/sh on the host as the worker account. Starts in the workspace. Full account access, including network. No interactive input."
                }
                _ => {
                    "Run /bin/sh in a disposable Debian container. Filtered workspace copy in /work, no host mounts or external network. Changes are discarded."
                }
            },
            json!({"script":{"type":"string","minLength":1,"maxLength":4096}}),
        ),
        "range" => (
            "Read a contiguous output page by zero-based UTF-8 byte offset. Use the omitted span in the preview.",
            json!({"handle":s,"offset":{"type":"integer","minimum":0},"bytes":{"type":"integer","minimum":1,"maximum":crate::protocol::OUTPUT_BYTES}}),
        ),
        _ => unreachable!(),
    };
    let required = props
        .as_object()
        .unwrap()
        .keys()
        .filter(|k| name != "spawn_agent" || *k == "task")
        .collect::<Vec<_>>();
    json!({"type":"function","function":{"name":name,"description":description,
        "parameters":{"type":"object","properties":props,"required":required,"additionalProperties":false}}})
}

impl Provider for ChatCompletions {
    fn max_concurrent_requests(&self) -> u8 {
        self.queue
            .as_ref()
            .map_or(self.profile.max_concurrent_requests, |q| {
                q.setting().unwrap_or(0)
            })
    }

    fn acquire(
        &self,
        control: Control<'_>,
        queued: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Option<super::InferencePermit>> {
        self.queue
            .as_ref()
            .map(|q| q.acquire(control, queued))
            .transpose()
    }

    #[cfg(feature = "gateway")]
    fn for_run(&self) -> Option<Box<dyn Provider>> {
        let mut scoped = self.clone();
        scoped.set_replay(ReplayStore::default());
        Some(Box::new(scoped))
    }

    #[cfg(feature = "gateway")]
    fn can_trim_observations(&self) -> bool {
        self.replay.as_ref().is_none_or(ReplayStore::can_trim)
    }
    fn label(&self) -> Option<&str> {
        Some(&self.label)
    }
    fn scope(&self) -> &str {
        &self.scope
    }
    fn limits(&self) -> Limits {
        Limits {
            context_tokens: self.profile.context_tokens,
            legacy_reply_tokens: None,
            legacy_output_bytes: None,
            ..self.limits
        }
    }
    fn input_bytes(&self, request: &ModelRequest) -> Result<usize> {
        if self.replay.is_none() {
            #[cfg(feature = "remote-provider")]
            return self.profile.input_size(request, self.image.as_deref());
            #[cfg(not(feature = "remote-provider"))]
            return Ok(self.profile.body(request)?.len());
        }
        #[cfg(feature = "remote-provider")]
        if let Some(image) = &self.image {
            return Ok(self.render(request, Some(""))?.len() + 4 * image.len().div_ceil(3));
        }
        Ok(self.render(request, None)?.len())
    }
    fn tools(&self, worker: &dyn crate::protocol::Tools) -> Vec<&'static str> {
        self.profile.tools(Some(worker))
    }
    #[cfg(feature = "gateway")]
    fn worker_sections(&self) -> Vec<crate::metadata::Section> {
        self.profile.worker_sections()
    }
    fn allows_tool_preamble(&self) -> bool {
        self.managed
            || self.profile.features.contains(&Feature::Replay)
            || self.profile.features.contains(&Feature::Anthropic)
    }

    fn stream(&self, request: &ModelRequest) -> Result<Stream> {
        static RUNNING: AtomicBool = AtomicBool::new(false);
        self.controlled(request, Control::new(&RUNNING, self.limits))
    }
    fn controlled<'a>(&self, r: &ModelRequest, control: Control<'a>) -> Result<LiveStream<'a>> {
        #[cfg(feature = "remote-provider")]
        let image = self.image.as_ref().map(|bytes| {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD.encode(bytes)
        });
        #[cfg(not(feature = "remote-provider"))]
        let image: Option<String> = None;
        let messages = self.profile.features.contains(&Feature::Anthropic);
        let mut req = self
            .client
            .post(&self.endpoint)
            .header("Content-Type", "application/json")
            .header("Accept", "text/event-stream")
            .body(self.render(r, image.as_deref())?);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let key = self.key.clone();
        #[cfg(feature = "gateway")]
        let key = if let Some((dir, uid)) = &self.plan {
            ensure!(!control.stopped(), "request stopped");
            Some(
                runtime
                    .block_on(crate::shared::chatgpt::token(dir, uid))
                    .map_err(|_| SignInRequired)?,
            )
        } else {
            key
        };
        if messages {
            req = req.header("anthropic-version", "2023-06-01");
        }
        if let Some(key) = &key {
            req = if messages {
                req.header("x-api-key", key)
            } else {
                req.bearer_auth(key)
            };
        }
        let response = wait(&runtime, control, async { req.send().await })?;
        if self.profile.subscription.is_some()
            && matches!(
                response.status(),
                reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
            )
        {
            // Do not forward the vendor's error body, cookies or sign-in URL.
            bail!(SignInRequired);
        }
        ensure!(response.status().is_success(), "endpoint refused request");
        // A terminal event may repeat the entire reply, JSON-escaped.
        // Bound an individual event, not the sum of all SSE framing.
        let event_bytes = usize::try_from(r.reply_tokens)
            .unwrap_or(usize::MAX)
            .saturating_mul(4 * 6)
            .saturating_add(128 * 1024);
        Ok(Box::new(Events {
            runtime,
            control,
            response,
            buffer: Vec::new(),
            event_bytes,
            decoder: if messages {
                VendorStream::Messages(anthropic::Decoder::new(key, event_bytes))
            } else if self.profile.subscription == Some(Subscription::ChatGpt) {
                VendorStream::Responses(sse::Decoder::new(key, event_bytes))
            } else {
                VendorStream::Chat(sse::Decoder::new(key, event_bytes))
            },
            replay: self.replay.clone(),
            scope: replay::target(&self.scope, r),
            step: r.observations.len(),
            preamble: String::new(),
            done: false,
        }))
    }
}

// Poll cancellation even while waiting for headers or the next network byte.
// Dropping the pending future and response closes the stream.
fn wait<T>(
    runtime: &Runtime,
    control: Control<'_>,
    future: impl Future<Output = reqwest::Result<T>>,
) -> Result<T> {
    runtime.block_on(async {
        let mut future = std::pin::pin!(future);
        loop {
            if control.stopped() {
                bail!("request stopped")
            }
            if let Ok(result) = tokio::time::timeout(Duration::from_millis(25), &mut future).await {
                return result.map_err(|_| anyhow::anyhow!("model transport failed"));
            }
        }
    })
}

// Keep provider wire formats and continuation data behind the same
// normalized public stream. No private state travels in a Chunk.
enum VendorStream {
    Chat(sse::Decoder),
    Responses(sse::Decoder),
    Messages(anthropic::Decoder),
}

impl VendorStream {
    fn line(&mut self, line: &str) -> Result<()> {
        match self {
            Self::Chat(d) => d.line(line),
            Self::Responses(d) => d.response_line(line),
            Self::Messages(d) => d.line(line),
        }
    }

    fn next(&mut self) -> Option<Chunk> {
        match self {
            Self::Chat(d) | Self::Responses(d) => d.ready.pop_front(),
            Self::Messages(d) => d.next(),
        }
    }

    fn continuation(&mut self) -> Result<Continuation> {
        match self {
            Self::Chat(d) => d.continuation(),
            Self::Messages(d) => d.continuation(),
            Self::Responses(_) => bail!("prompt only"),
        }
    }
}

struct Events<'a> {
    runtime: Runtime,
    control: Control<'a>,
    response: reqwest::Response,
    buffer: Vec<u8>,
    event_bytes: usize,
    decoder: VendorStream,
    replay: Option<ReplayStore>,
    scope: [u8; 32],
    step: usize,
    preamble: String,
    done: bool,
}

impl Events<'_> {
    fn read(&mut self) -> Result<Chunk> {
        loop {
            if let Some(chunk) = self.decoder.next() {
                if let Some(store) = &self.replay {
                    match &chunk {
                        Chunk::Text(t) => self.preamble.push_str(t),
                        Chunk::ToolJson(raw) => {
                            let mut metadata = self.decoder.continuation()?;
                            metadata.preamble = std::mem::take(&mut self.preamble);
                            store.record(
                                self.scope,
                                self.step,
                                raw,
                                metadata,
                                matches!(self.decoder, VendorStream::Messages(_)),
                            )?;
                        }
                        _ => (),
                    }
                }
                return Ok(chunk);
            }
            if let Some(end) = self.buffer.iter().position(|b| *b == b'\n') {
                let line = self.buffer.drain(..=end).collect::<Vec<_>>();
                let line = std::str::from_utf8(&line)?.trim_end_matches(['\r', '\n']);
                self.decoder.line(line)?;
            } else {
                let chunk = wait(&self.runtime, self.control, self.response.chunk())?
                    .context("incomplete stream")?;
                ensure!(
                    self.buffer.len() + chunk.len() <= self.event_bytes,
                    "oversize stream buffer"
                );
                self.buffer.extend_from_slice(&chunk);
            }
        }
    }
}

impl Iterator for Events<'_> {
    type Item = Result<Chunk>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let item = self.read();
        self.done = matches!(item, Ok(Chunk::Stop) | Err(_));
        Some(item)
    }
}

#[cfg(test)]
mod replay_tests {
    use super::*;
    use crate::agent::Observation;
    use crate::protocol::{SourceLine, Tool};

    #[cfg(feature = "gateway")]
    #[test]
    fn private_replay_is_scoped_and_charged_in_the_vendor_format() -> Result<()> {
        for (endpoint, native) in [
            ("http://127.0.0.1/v1", false),
            ("http://127.0.0.1/v1/messages", true),
        ] {
            let mut model = ChatCompletions::managed(
                "test",
                json!({
                    "endpoint": endpoint, "destination":"local", "outbound":"workspace",
                    "model":"fixture", "features":["read"], "context_tokens": 4096
                }),
            )?;
            let mut r: ModelRequest = serde_json::from_value(json!({
                "instruction":"Help", "user":"Inspect", "tools":["list"],
                "observations":[], "reply_tokens":512
            }))?;
            let store = ReplayStore::default();
            model.set_replay(store.clone());
            let target = replay::target(model.scope(), &r);
            let raw = r#"{"tool":"list","path":"."}"#;
            let action: Tool = serde_json::from_str(raw)?;
            for (step, id) in ["first-vendor-id", "latest-vendor-id"]
                .into_iter()
                .enumerate()
            {
                let metadata = Continuation {
                    id: id.into(),
                    preamble: "Looking up files".into(),
                    arguments: Some(r#"{ "path": "." }"#.into()),
                    ..Continuation::default()
                };
                store.record(target, step, raw, metadata, native)?;
                assert!(super::super::budget::report_reserve(&model, &r, &action, 4096)?.is_some());
                r.observations.push(Observation {
                    action: action.clone(),
                    result: ToolResult::Denied,
                });
                assert_eq!(
                    model.input_bytes(&r)?,
                    model.profile.body(&r)?.len() + store.overhead_bytes()
                );
                assert!(model.for_run().unwrap().input_bytes(&r).is_err());
            }
            r.observations.remove(0);
            assert!(model.input_bytes(&r).is_err());
            r.tools.clear();
            let body = String::from_utf8(model.render(&r, None)?)?;
            assert!(body.contains("latest-vendor-id") && !body.contains("first-vendor-id"));
            r.user.push_str(" different");
            assert!(model.input_bytes(&r).is_err());
            assert!(
                store
                    .messages(replay::target("another profile", &r), &r)
                    .is_err()
            );
        }
        Ok(())
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn required_reasoning_prevents_omitting_earlier_calls() -> Result<()> {
        let store = ReplayStore::default();
        let mut r: ModelRequest = serde_json::from_value(json!({
            "instruction":"Help", "user":"Inspect", "tools":[],
            "observations":[], "reply_tokens":512
        }))?;
        let raw = r#"{"tool":"list","path":"."}"#;
        let scope = replay::target("vendor", &r);
        assert!(
            store
                .record(
                    scope,
                    0,
                    r#"{"tool":"list","path":".","path":"x"}"#,
                    Continuation {
                        id: "id".into(),
                        ..Continuation::default()
                    },
                    false
                )
                .is_err()
        );
        store.record(
            scope,
            0,
            raw,
            Continuation {
                id: "id".into(),
                reasoning: Some("private".into()),
                ..Continuation::default()
            },
            false,
        )?;
        assert!(!store.can_trim());
        assert!(store.messages(scope, &r).is_err());
        r.observations.push(Observation {
            action: serde_json::from_str(raw)?,
            result: ToolResult::Denied,
        });
        assert!(!serde_json::to_string(&r)?.contains("private"));
        assert_eq!(
            store.messages(scope, &r)?[0].0["reasoning_content"],
            "private"
        );
        Ok(())
    }

    #[test]
    fn messages_protocol_comes_only_from_the_pinned_endpoint() -> Result<()> {
        let configured = |endpoint: &str, features: Value| -> Result<_> {
            ChatCompletions::configured(
                serde_json::from_value(json!({
                    "endpoint":endpoint,"destination":"local","outbound":"prompt_only",
                    "model":"fixture","features":features,"context_tokens":4096
                }))?,
                "test",
                None,
                None,
            )
        };
        let model = configured("http://127.0.0.1/v1/messages", json!(["usage"]))?;
        assert!(model.profile.features.contains(&Feature::Anthropic));
        assert!(model.profile.tools(None).is_empty());
        assert!(configured("http://127.0.0.1/v1", json!(["anthropic"])).is_err());
        assert!(configured("http://127.0.0.1/v1/messages", json!(["read"])).is_err());
        Ok(())
    }

    #[test]
    fn compact_reads_preserve_empty_noncontiguous_and_truncated_results() -> Result<()> {
        let row = |number| SourceLine {
            number,
            text: "a \"quoted\" λ".into(),
        };
        let observation = |lines| Observation {
            action: Tool::Read {
                path: "file".into(),
                start: 3,
                count: 2,
            },
            result: ToolResult::Read {
                revision: None,
                start: None,
                end: None,
                next_start: None,
                lines,
                truncated: true,
            },
        };
        let contiguous = observation(vec![row(3), row(4)]);
        let compact: Value = serde_json::from_str(&result_content(&contiguous)?)?;
        assert_eq!(
            compact,
            json!({"start":3,"lines":[row(3).text,row(4).text],"truncated":true})
        );
        for rows in [vec![], vec![row(3), row(6)]] {
            let o = observation(rows);
            assert_eq!(result_content(&o)?, serde_json::to_string(&o.result)?);
        }
        let oversized = observation((3..100).map(row).collect());
        assert!(result_content(&oversized).is_err());
        Ok(())
    }
}
