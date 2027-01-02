//! Provider-only wire protocol over the enrolled connection. No worker jobs.
use super::*;
use crate::{
    agent::{Counts, Limits, ModelRequest},
    protocol::{
        Tool,
        provider::{Destination, ErrorCode, Feature, Outbound, PublicProfile},
    },
};
use serde::Deserialize;
use std::time::Instant;
use tokio::time::interval;

mod transfer;
#[cfg(feature = "gateway")]
use transfer::Attachment;
use transfer::{ChannelKey, ImageRef, Patch};

const MAX_PROFILES: usize = 32;
// Only this many deltas may be outstanding, regardless of socket buffers.
// A acknowledges consumption, so a slow run also slows the HTTP reader on B.
const WINDOW: usize = 8;
// Match the gateway's bounded number of live runs on one link.
const MAX_IN_FLIGHT: usize = 32;

#[cfg(feature = "gateway")]
mod inbound;
#[cfg(feature = "remote-provider")]
pub(super) mod outbound;
#[cfg(feature = "remote-provider")]
mod quota;
#[cfg(feature = "gateway")]
pub(super) use inbound::{Problem, Providers, Remote};

pub(super) fn is_provider_identity(der: &CertificateDer<'_>) -> Result<bool> {
    // The reserved SAN distinguishes locally generated roles. It conveys no
    // trust by itself. Both the invitation and reconnect require the exact pin.
    Ok(webpki::EndEntityCert::try_from(der)?
        .valid_dns_names()
        .any(|s| s.eq_ignore_ascii_case(PROVIDER_ROLE)))
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Frame {
    ProviderHello {
        provider: String,
        presence_seconds: Cadence,
        invite: Option<String>,
    },
    Offer {
        accounts: Vec<Uuid>,
    },
    Accept {
        accounts: Vec<Uuid>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        profiles: Vec<Advertisement>,
    },
    ProviderWelcome {},
    Revoked {},
    Beat {},
    Infer {
        id: Uuid,
        request: Box<Inference>,
    },
    // Staging is never a billable operation. Only Dispatch can start a
    // staged request, after reconstruction and a fresh authorization check.
    Prepare {
        id: Uuid,
        target: ChannelKey,
        deadline_ms: u64,
        image: Option<ImageRef>,
    },
    Ready {
        id: Uuid,
        version: Option<String>,
        cached: bool,
    },
    Payload {
        id: Uuid,
        patch: Patch,
    },
    Dispatch {
        id: Uuid,
    },
    Queued {
        id: Uuid,
    },
    Started {
        id: Uuid,
    },
    Capacity {
        profile: String,
        max_concurrent_requests: u8,
    },
    Ack {
        id: Uuid,
    },
    Cancel {
        id: Uuid,
    },
    Delta {
        id: Uuid,
        text: String,
    },
    Finished {
        id: Uuid,
        tool: Option<Tool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replay_bytes: Option<u32>,
        usage: Option<Counts>,
    },
    Failed {
        id: Uuid,
        code: ErrorCode,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Inference {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn: Option<Uuid>,
    session: Uuid,
    access: Access,
    profile: String,
    revision: String,
    deadline_ms: u64,
    context: ModelRequest,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
struct Access {
    account: Uuid,
    segment: String,
}

// A uses the advertised bounds for history compaction and the run budget.
// B still enforces its local configuration independently.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Advertisement {
    profile: PublicProfile,
    limits: Limits,
    billing_owner: String,
    revision: String,
    audience: Vec<Access>,
}

fn validate(profiles: &[Advertisement], accounts: &[Uuid]) -> Result<()> {
    ensure!(profiles.len() <= MAX_PROFILES, "too many profiles");
    let mut names = std::collections::BTreeSet::new();
    for ad in profiles {
        let p = &ad.profile;
        if p.subscription.is_some() {
            ensure!(
                p.subscription == Some(crate::protocol::provider::Subscription::OllamaCloud)
                    && p.origin == "https://ollama.com"
                    && p.destination == Destination::Hosted
                    && p.outbound == Outbound::PromptOnly
                    && p.model.ends_with(":cloud")
                    && p.features.is_empty()
                    && ad
                        .audience
                        .iter()
                        .all(|a| a.account == ad.audience[0].account),
                "invalid subscription publication"
            );
        }
        ad.limits.validate(p.context_tokens)?;
        name(&p.name)?;
        name(&ad.billing_owner)?;
        let url = reqwest::Url::parse(&p.origin)?;
        let address = url
            .host_str()
            .context("missing host")?
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .ok();
        let local = address.is_some_and(|ip| ip.is_loopback());
        let destination_ok = match p.destination {
            Destination::Local => local,
            Destination::Hosted => !local && url.scheme() == "https",
            Destination::Tailnet => match address {
                None => true, // The DNS name's private IP pin remains on B.
                Some(std::net::IpAddr::V4(ip)) => tailnet(ip).is_ok(),
                Some(_) => false,
            },
        };
        ensure!(
            names.insert(&p.name)
                && ad.revision.len() == 64
                && ad.revision.bytes().all(|b| b.is_ascii_hexdigit())
                && (1..=128).contains(&p.model.len())
                && p.model.bytes().all(|b| b.is_ascii_graphic())
                && p.origin.len() <= 512
                && matches!(url.scheme(), "https" | "http")
                && url.origin().ascii_serialization() == p.origin
                && destination_ok
                && p.context_tokens > 1
                && p.max_concurrent_requests <= 32
                && p.features
                    .iter()
                    .enumerate()
                    .all(|(i, f)| !p.features[..i].contains(f))
                && (!p.features.contains(&Feature::Anthropic)
                    || p.outbound == Outbound::PromptOnly
                    || p.features.contains(&Feature::Replay))
                && (p.outbound == Outbound::Workspace
                    || p.features
                        .iter()
                        .all(|f| matches!(f, Feature::Usage | Feature::Anthropic))),
            "invalid public profile"
        );
        ensure!(
            !ad.audience.is_empty()
                && ad.audience.windows(2).all(|w| w[0] < w[1])
                && ad.audience.iter().all(|a| name(&a.segment).is_ok()
                    && accounts.binary_search(&a.account).is_ok()),
            "invalid profile audience"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn advertisements_are_public_bounded_and_scoped_to_accepted_accounts() -> Result<()> {
        let account = Uuid::new_v4();
        let profile = json!({
            "name":"chat", "model":"model", "destination":"local", "features":["usage"],
            "origin":"http://127.0.0.1:8080", "context_tokens":8192, "outbound":"prompt_only",
        });
        let ad = json!({
            "profile":profile, "limits": Limits::default(), "revision":digest("private scope"), "billing_owner":"ari",
            "audience":[{"account":account, "segment":"lab"}],
        });
        let check = |value| -> Result<()> {
            let profiles: Vec<Advertisement> = serde_json::from_value(value)?;
            validate(&profiles, &[account])
        };
        check(json!([ad]))?;
        assert!(check(json!([ad, ad])).is_err());
        assert!(validate(&[serde_json::from_value(ad.clone())?], &[Uuid::new_v4()]).is_err());
        for (field, value) in [
            ("origin", json!("http://127.0.0.1/private")),
            ("origin", json!("http://key@127.0.0.1")),
            ("origin", json!("http://127.0.0.1?key=private")),
            ("destination", json!("hosted")),
            ("model", json!("bad\r\nheader")),
            ("name", json!("device/chat")),
            ("features", json!(["read"])),
            ("secret_file", json!("/private")),
            ("ca_file", json!("/private")),
            ("endpoint", json!("http://127.0.0.1/v1")),
        ] {
            let mut bad = ad.clone();
            bad["profile"][field] = value;
            assert!(check(json!([bad])).is_err(), "{field}");
        }
        Ok(())
    }

    #[test]
    fn inference_has_no_route_authentication_or_schema_overrides() -> Result<()> {
        let frame = json!({
            "kind":"infer", "id":Uuid::new_v4(),
            "request":{
                "session":Uuid::new_v4(), "deadline_ms":now()+1000, "profile":"chat",
                "revision":digest("target"),
                "access":{"account":Uuid::new_v4(), "segment":"lab"},
                "context":{"instruction":"answer", "tools":[], "user":"text",
                           "observations":[], "reply_tokens":32}
            }
        });
        serde_json::from_value::<Frame>(frame.clone())?;
        for path in ["", "/request", "/request/context"] {
            for field in [
                "url",
                "endpoint",
                "headers",
                "authorization",
                "secret_file",
                "model",
                "issuer",
            ] {
                let mut invalid = frame.clone();
                invalid.pointer_mut(path).unwrap()[field] = json!("override");
                assert!(
                    serde_json::from_value::<Frame>(invalid).is_err(),
                    "{path}/{field}"
                );
            }
        }
        let mut invalid = frame;
        invalid["request"]["context"]["tools"] = json!([{"name":"read","parameters":{}}]);
        assert!(serde_json::from_value::<Frame>(invalid).is_err());
        Ok(())
    }

    #[test]
    fn profile_constrains_schemas_and_prior_results_on_both_ends() -> Result<()> {
        let mut profile = PublicProfile {
            subscription: None,
            name: "chat".into(),
            model: "model".into(),
            origin: "http://127.0.0.1".into(),
            destination: Destination::Local,
            outbound: Outbound::PromptOnly,
            features: vec![Feature::Usage],
            context_tokens: 8192,
            max_concurrent_requests: 0,
        };
        let mut context: ModelRequest = serde_json::from_value(json!({
            "instruction":"answer","user":"hi","history":"conversation","reply_tokens":32,
            "tools":[], "observations":[]
        }))?;
        profile.body(&context)?;
        context.tools.push("read".into());
        assert!(profile.body(&context).is_err());
        context.tools.clear();
        context.observations.push(serde_json::from_value(json!({
            "action":{"tool":"read","path":"example","start":1,"count":1},
            "result":{"result":"read","lines":[],"truncated":false}
        }))?);
        assert!(profile.body(&context).is_err());
        profile.outbound = Outbound::Workspace;
        context.tools.push("read".into());
        assert!(profile.body(&context).is_err());
        profile.features.push(Feature::Read);
        profile.body(&context)?;
        for name in ["read", "patch", "range", "shell"] {
            context.tools.push(name.into());
            assert!(profile.body(&context).is_err());
            context.tools.pop();
        }
        context.observations[0].result = protocol::ToolResult::Applied;
        assert!(profile.body(&context).is_err());
        Ok(())
    }
}
