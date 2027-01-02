//! One request-scoped view for discovery, selection and authorized replay.
//! Only a qualified selector can address a remote device. No fallback by name.
use super::{
    api::App,
    state::{Client, Rights, Scope},
    *,
};
use crate::{
    agent::{Mock, Provider, profile::ChatCompletions},
    protocol::provider::{Destination, Feature, Outbound, PublicProfile},
};
use rusqlite::Connection;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Serialize)]
pub(super) struct Model {
    pub selector: String,
    pub provider: String,
    billing_owner: String,
    #[serde(flatten)]
    profile: PublicProfile,
    #[serde(skip)]
    pub binding: Option<String>,
    #[serde(skip)]
    pub revision: String,
}

impl Model {
    pub fn max_concurrent_requests(&self) -> u8 {
        self.profile.max_concurrent_requests
    }

    pub fn offers_tool(&self, name: &str) -> bool {
        self.profile.tools(None).contains(&name)
    }

    pub fn context_tokens(&self) -> u64 {
        self.profile.context_tokens
    }

    pub fn is_fleet(&self) -> bool {
        self.selector.starts_with("fleet-")
            && self
                .binding
                .as_deref()
                .is_some_and(|b| b.starts_with("fleet-"))
    }

    pub fn allows_command(&self, tool: &str) -> bool {
        self.profile.outbound == Outbound::Workspace
            && match tool {
                "shell" | "powershell" => self.profile.features.contains(&Feature::Host),
                "sandbox" => self.profile.features.contains(&Feature::Sandbox),
                _ => false,
            }
    }

    // A remembered selector must still point to the same destination.
    // This opaque comparison value never substitutes for a grant.
    pub fn choice(&self, agent: &str) -> String {
        digest(format!("{agent}:{}:{}", self.selector, self.revision))
    }

    pub fn remote(
        device: &str,
        binding: &str,
        revision: &str,
        billing_owner: &str,
        profile: &PublicProfile,
    ) -> Result<Self> {
        // Bind even a reused provider-supplied revision to the metadata shown
        // to the user. Include the enrollment in prompt preference scope too.
        let mut destination = profile.clone();
        destination.max_concurrent_requests = 0;
        Ok(Self {
            selector: format!("{device}/{}", profile.name),
            provider: device.into(),
            billing_owner: billing_owner.into(),
            profile: profile.clone(),
            binding: Some(binding.into()),
            revision: digest(serde_json::to_vec(&(
                device,
                binding,
                revision,
                billing_owner,
                destination,
            ))?),
        })
    }

    pub fn label(&self) -> String {
        let p = &self.profile;
        let destination = match p.destination {
            Destination::Local => "local",
            Destination::Hosted => "hosted",
            Destination::Tailnet => "tailnet",
        };
        let disclosure = match p.outbound {
            Outbound::PromptOnly => "prompt_only",
            Outbound::Workspace => "workspace",
        };
        let features = p
            .features
            .iter()
            .map(|feature| match feature {
                Feature::Read => "read",
                Feature::Grep => "grep",
                Feature::Create => "create",
                Feature::Patch => "patch",
                Feature::Test => "test",
                Feature::Host => "host",
                Feature::Sandbox => "sandbox",
                Feature::WorkerSystem => "worker_system",
                Feature::WorkerGpus => "worker_gpus",
                Feature::WorkerNetwork => "worker_network",
                Feature::Usage => "usage",
                Feature::WebSearch => "web_search",
                Feature::FetchPage => "fetch_page",
                Feature::Browser => "browser",
                Feature::Images => "images",
                Feature::Compact => "compact",
                Feature::Anthropic => "anthropic",
                Feature::Replay => "replay",
            })
            .collect::<Vec<_>>()
            .join(", ");
        let features = if features.is_empty() {
            "none"
        } else {
            &features
        };
        let access = if p.subscription.is_some() {
            "subscription / "
        } else {
            ""
        };
        format!(
            "{} via {} / {} / {destination} {} / {access}billing {} / {disclosure} / features {features} / {} tokens",
            p.name, self.provider, p.model, p.origin, self.billing_owner, p.context_tokens
        )
    }
}

pub(super) fn direct(
    app: &App,
    db: &Connection,
    client: &Client,
    id: &str,
) -> Result<(Model, Box<dyn Provider>, u32)> {
    let actor = client.actor.as_str();
    let Some(cfg) = app.cfg.profiles.get(id) else {
        ensure!(
            app.cfg.browser_providers && id.starts_with("web-"),
            "unknown profile"
        );
        let (provider, quota, binding) = browser_profiles::resolve(&app.dir, db, client, id)?;
        let revision = digest(serde_json::to_vec(&(actor, binding, provider.scope()))?);
        return Ok((
            Model {
                selector: id.into(),
                provider: "gateway".into(),
                billing_owner: actor.into(),
                profile: provider.profile.clone(),
                binding: None,
                revision,
            },
            Box::new(provider),
            quota,
        ));
    };
    ensure!(
        cfg.owner.as_deref().is_none_or(|s| s == actor) && cfg.daily_runs > 0,
        "private profile"
    );
    if let Some(model) = &cfg.chatgpt_model {
        ensure!(
            id == "chatgpt" && cfg.owner.as_deref() == Some(actor),
            "private subscription"
        );
        let uid: String = db.query_row(
            "SELECT uid FROM accounts WHERE name=? AND owner",
            [actor],
            |r| r.get(0),
        )?;
        let binding = chatgpt::binding(&app.dir, &uid)?;
        let mut provider = ChatCompletions::chatgpt(&app.dir, &uid, model)?;
        let limit = cfg.max_concurrent_requests;
        ensure!(limit <= 32, "maximum concurrent requests must be 0–32");
        provider.profile.max_concurrent_requests = limit;
        provider.schedule(&app.dir.join("gateway.json"), move || Ok(limit));
        let revision = digest(serde_json::to_vec(&(actor, binding, provider.scope()))?);
        return Ok((
            Model {
                selector: id.into(),
                provider: "gateway".into(),
                billing_owner: actor.into(),
                profile: provider.profile.clone(),
                binding: None,
                revision,
            },
            Box::new(provider),
            cfg.daily_runs,
        ));
    }
    let (profile, provider): (_, Box<dyn Provider>) = if id == "mock" {
        let mock = Mock {
            delay: Duration::from_millis(25),
        };
        (
            PublicProfile {
                subscription: None,
                name: id.into(),
                model: id.into(),
                origin: "offline".into(),
                destination: Destination::Local,
                outbound: Outbound::Workspace,
                features: vec![Feature::Read],
                context_tokens: mock.limits().context_tokens,
                max_concurrent_requests: 0,
            },
            Box::new(mock),
        )
    } else {
        let model = ChatCompletions::shared(&app.dir.join("profiles.json"), id)?;
        (model.profile.clone(), Box::new(model))
    };
    // Preserve the exact pre-provider digest, including the configured owner.
    let revision = digest(serde_json::to_vec(&(&cfg.owner, provider.scope()))?);
    let billing_owner = if id == "mock" {
        "none"
    } else {
        cfg.owner.as_deref().unwrap_or("gateway")
    };
    Ok((
        Model {
            selector: id.into(),
            provider: "gateway".into(),
            billing_owner: billing_owner.into(),
            profile,
            binding: None,
            revision,
        },
        provider,
        cfg.daily_runs,
    ))
}

pub(super) struct Catalog<'a> {
    app: &'a App,
    db: &'a Connection,
    client: &'a Client,
    automatic: BTreeSet<String>,
    models: BTreeMap<String, Option<Model>>,
}

impl<'a> Catalog<'a> {
    pub fn new(app: &'a App, db: &'a Connection, client: &'a Client) -> Result<Self> {
        let mut models: BTreeMap<String, Option<Model>> = app
            .hub
            .providers
            .authorized(db, client)?
            .into_iter()
            .map(|m| (m.selector.clone(), Some(m)))
            .collect();
        for model in app.fleet.authorized() {
            models.insert(model.selector.clone(), Some(model));
        }
        let owner = super::fleet::is_owner(db, client);
        // Snapshot automatically available selectors before any explicitly
        // granted direct profiles are loaded into the per-request cache.
        let mut automatic = BTreeSet::new();
        if owner {
            automatic.extend(
                models
                    .values()
                    .flatten()
                    .filter(|m| app.manager.managed || m.is_fleet())
                    .map(|m| m.selector.clone()),
            );
            if app.cfg.browser_providers {
                automatic.extend(browser_profiles::owner_profile_ids(db, client)?);
            }
        }
        Ok(Self {
            app,
            db,
            client,
            automatic,
            models,
        })
    }

    pub fn owner_selectors(&self) -> &BTreeSet<String> {
        &self.automatic
    }

    pub fn get(&mut self, rights: &Rights, selector: &str) -> Option<Model> {
        if !(rights.contains("read") || rights.contains("chat"))
            || !rights.contains("history")
            || (!self.automatic.contains(selector)
                && !rights.contains(&format!("model-{selector}")))
        {
            return None;
        }
        // Load a direct profile at most once per request, only after the
        // worker grant check. Never send credentials or the private URL.
        self.models
            .entry(selector.into())
            .or_insert_with(|| {
                if selector.contains('/') {
                    return None;
                }
                match direct(self.app, self.db, self.client, selector) {
                    Ok((m, _, _)) => Some(m),
                    Err(err) => {
                        eprintln!("Model profile {selector} unavailable: {err}");
                        None
                    }
                }
            })
            .clone()
    }

    pub fn pinned(&mut self, db: &Connection, scope: &Scope) -> Option<Model> {
        let rights = self.client.rights(db, &scope.worker).ok()?;
        self.get(&rights, &scope.profile)
            .filter(|m| m.binding == scope.provider_binding && m.revision == scope.destination)
    }
}
