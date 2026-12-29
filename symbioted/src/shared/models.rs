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
use std::collections::BTreeMap;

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
                profile,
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
                Feature::Patch => "patch",
                Feature::Test => "test",
                Feature::Host => "host",
                Feature::Sandbox => "sandbox",
                Feature::Usage => "usage",
                Feature::WebSearch => "web_search",
                Feature::FetchPage => "fetch_page",
                Feature::Browser => "browser",
                Feature::Images => "images",
                Feature::Compact => "compact",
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

pub(super) fn direct(app: &App, actor: &str, id: &str) -> Result<(Model, Box<dyn Provider>)> {
    let cfg = app.cfg.profiles.get(id).context("unknown profile")?;
    ensure!(
        cfg.owner.as_deref().is_none_or(|s| s == actor) && cfg.daily_runs > 0,
        "private profile"
    );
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
    ))
}

pub(super) struct Catalog<'a> {
    app: &'a App,
    client: &'a Client,
    models: BTreeMap<String, Option<Model>>,
}

impl<'a> Catalog<'a> {
    pub fn new(app: &'a App, db: &Connection, client: &'a Client) -> Result<Self> {
        let models = app
            .hub
            .providers
            .authorized(db, client)?
            .into_iter()
            .map(|m| (m.selector.clone(), Some(m)))
            .collect();
        Ok(Self {
            app,
            client,
            models,
        })
    }

    pub fn get(&mut self, rights: &Rights, selector: &str) -> Option<Model> {
        if !rights.contains("read")
            || !rights.contains("history")
            || !rights.contains(&format!("model-{selector}"))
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
                direct(self.app, &self.client.actor, selector)
                    .ok()
                    .map(|(m, _)| m)
            })
            .clone()
    }

    pub fn pinned(&mut self, db: &Connection, scope: &Scope) -> Option<Model> {
        let rights = self.client.rights(db, &scope.worker).ok()?;
        self.get(&rights, &scope.profile)
            .filter(|m| m.binding == scope.provider_binding && m.revision == scope.destination)
    }
}
