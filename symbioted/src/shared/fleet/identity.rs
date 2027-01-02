//! A destination pin is local to one gateway. The wire identity instead
//! names an immutable Nexus enrollment and the publisher's actual revision.
use super::*;

impl ProviderIdentity {
    /// Resolve the parent's *pinned* selector against the publisher now. Never
    /// recover the publisher from the shortened selector, label or model name.
    pub(in crate::shared) async fn from_parent(
        app: &App,
        client: &Client,
        scope: &state::Scope,
    ) -> Result<Self> {
        let directory = app.fleet.owner_directory(client).await?;
        let publisher = match &scope.provider_binding {
            Some(binding) => directory
                .iter()
                .find(|p| format!("fleet-{}", p.id.simple()) == *binding),
            None => directory.iter().find(|p| p.pin == app.fleet.own_pin),
        }
        .context("provider is not published through Nexus")?;
        let profile = match scope.profile.split_once('/') {
            Some((_, id)) if scope.provider_binding.is_some() => id,
            None if scope.provider_binding.is_none() => &scope.profile,
            _ => bail!("invalid provider selector"),
        };
        let (identity, model) = resolve(app, client, publisher, profile, None, false).await?;
        ensure!(
            scope.provider_binding == model.binding
                && scope.destination == model.revision
                && scope.profile == model.selector,
            "parent provider changed"
        );
        Ok(identity)
    }

    /// Validate a publication without contacting its model service.
    pub(in crate::shared) async fn verify(&self, app: &App, client: &Client) -> Result<Model> {
        self.verify_inner(app, client, false, false).await
    }

    /// Use immediately before attaching a folder or accepting a turn. This
    /// also checks reachability at the publisher without sending a prompt.
    pub(in crate::shared) async fn verify_for_handoff(
        &self,
        app: &App,
        client: &Client,
    ) -> Result<Model> {
        self.verify_inner(app, client, true, false).await
    }

    // Exhausting today's last admission does not invalidate an already
    // executing request. The publisher still charges each new admission.
    pub(in crate::shared) async fn verify_active(
        &self,
        app: &App,
        client: &Client,
    ) -> Result<Model> {
        self.verify_inner(app, client, false, true).await
    }

    async fn verify_inner(
        &self,
        app: &App,
        client: &Client,
        handoff: bool,
        active: bool,
    ) -> Result<Model> {
        let directory = app.fleet.owner_directory(client).await?;
        let publisher = directory
            .iter()
            .find(|p| p.id == self.publisher)
            .context("provider enrollment unavailable")?;
        let (actual, model) = resolve(
            app,
            client,
            publisher,
            &self.profile,
            handoff.then_some(self),
            active,
        )
        .await?;
        ensure!(&actual == self, "published provider changed");
        Ok(model)
    }
}

pub(super) async fn probe(dir: &Path, profile: &str, expected: &str) -> Result<()> {
    let model = {
        let db = state::open(dir)?;
        let (model, limit, revision) = browser_profiles::resolve_fleet(dir, &db, profile)?;
        ensure!(
            revision == expected && shared_usage(&db, profile, now() as i64 / 86_400_000)? < limit,
            "published provider unavailable"
        );
        model
    };
    ensure!(model.reachable().await, "provider service unavailable");
    Ok(())
}

async fn resolve(
    app: &App,
    client: &Client,
    publisher: &Peer,
    profile: &str,
    preflight: Option<&ProviderIdentity>,
    active: bool,
) -> Result<(ProviderIdentity, Model)> {
    name(profile)?;
    ensure!(
        publisher.online && publisher.share_providers && profile.starts_with("web-"),
        "provider is not available to the fleet"
    );
    let (revision, model) = if publisher.pin == app.fleet.own_pin {
        if let Some(id) = preflight {
            probe(&app.dir, profile, &id.revision).await?;
        }
        // Read publication and owner binding in the same snapshot. A direct
        // profile revision also includes the local account and is not portable.
        let db = state::open(&app.dir)?;
        let tx = db.unchecked_transaction()?;
        client.valid(&tx)?;
        ensure!(
            browser_profiles::owner_approval(&tx, client, profile).is_some(),
            "private provider"
        );
        let (_, limit, revision) = browser_profiles::resolve_fleet(&app.dir, &tx, profile)?;
        ensure!(
            active || shared_usage(&tx, profile, now() as i64 / 86_400_000)? < limit,
            "provider quota exhausted"
        );
        let (model, _, _) = models::direct(app, &tx, client, profile)?;
        (revision, model)
    } else {
        let link = relay::Link::managed(&app.dir, true)?;
        let cert = publisher.der()?;
        let items = fetch_catalog(&link, publisher.id, cert.clone(), preflight).await?;
        let mut matches = items.into_iter().filter(|item| item.id == profile);
        let item = matches.next().context("provider not published")?;
        ensure!(
            matches.next().is_none() && (active || item.available),
            "provider unavailable or ambiguous"
        );
        let entry = CachedModel::advertised(publisher, cert, item)?;
        let model = entry.model.clone();
        let revision = entry.remote_revision.clone();
        // Make the exact checked model usable immediately, even before the
        // first periodic catalog refresh. Later activation still checks its pin.
        let mut models = app.fleet.models.lock().unwrap();
        models.retain(|m| m.peer_id != publisher.id || m.profile_id != profile);
        models.push(entry);
        models.sort_by(|a, b| a.model.selector.cmp(&b.model.selector));
        (revision, model)
    };
    Ok((
        ProviderIdentity {
            publisher: publisher.id,
            profile: profile.into(),
            revision,
        },
        model,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::profile::ChatCompletions;

    #[tokio::test]
    async fn handoff_probe_is_credential_free_unmetered_and_refuses_offline_or_stale_models()
    -> Result<()> {
        use tokio::{io::AsyncReadExt, net::TcpListener};
        let temp = tempfile::tempdir()?;
        let dir = temp.path().canonicalize()?;
        let db = state::init(&dir)?;
        let service = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}/v1", service.local_addr()?);
        let secret = Uuid::new_v4().to_string();
        create(&dir.join(&secret), b"synthetic-secret")?;
        let spec = serde_json::json!({
            "endpoint":endpoint, "destination":"local", "read":true,
            "model":"demo", "context_tokens":8192, "daily_runs":2, "share_fleet":true
        });
        db.execute(
            "INSERT INTO browser_profiles VALUES('web-test','owner','lab',?,?,'version','binding')",
            rusqlite::params![spec.to_string(), secret],
        )?;
        let publication = browser_profiles::shared_for_fleet(&dir, &db)?
            .pop()
            .unwrap();
        let (model, _, revision) = browser_profiles::resolve_fleet(&dir, &db, "web-test")?;
        assert_eq!(revision, publication.revision);
        assert_ne!(
            revision,
            digest(serde_json::to_vec(&("owner", "binding", model.scope()))?)
        );
        assert!(probe(&dir, "web-test", "stale").await.is_err());
        assert!(
            timeout(Duration::from_millis(20), service.accept())
                .await
                .is_err()
        );
        let server = async {
            let (mut tcp, _) = service.accept().await?;
            let mut buf = [0; 2048];
            let n = tcp.read(&mut buf).await?;
            let raw = std::str::from_utf8(&buf[..n])?;
            assert!(raw.starts_with("HEAD /v1/chat/completions "));
            assert!(!raw.contains("synthetic-secret"));
            tcp.write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n")
                .await?;
            Ok::<_, anyhow::Error>(())
        };
        tokio::try_join!(server, probe(&dir, "web-test", &revision))?;
        assert_eq!(shared_usage(&db, "web-test", now() as i64 / 86_400_000)?, 0);
        drop(service);
        assert!(probe(&dir, "web-test", &revision).await.is_err());
        Ok(())
    }

    #[test]
    fn identity_pins_enrollment_profile_and_canonical_revision() -> Result<()> {
        let model = ChatCompletions::managed(
            "web-shared",
            serde_json::json!({
                "endpoint":"http://127.0.0.1:11434/v1","destination":"local",
                "model":"fixture","context_tokens":16384,"features":["read"],"outbound":"workspace"
            }),
        )?;
        let canonical = digest(serde_json::to_vec(&("binding", model.scope()))?);
        let identity = ProviderIdentity {
            publisher: Uuid::new_v4(),
            profile: "web-shared".into(),
            revision: canonical.clone(),
        };
        let wrapped = Model::remote(
            "fleet-a",
            "enrollment",
            &canonical,
            "publisher",
            &model.profile,
        )?;
        for other in [
            ProviderIdentity {
                publisher: Uuid::new_v4(),
                ..identity.clone()
            },
            ProviderIdentity {
                profile: "web-other".into(),
                ..identity.clone()
            },
            ProviderIdentity {
                revision: wrapped.revision,
                ..identity.clone()
            },
            ProviderIdentity {
                revision: digest("changed"),
                ..identity.clone()
            },
        ] {
            assert_ne!(identity, other);
        }
        Ok(())
    }
}
