//! Client-side routing only. Each host authenticates its own client file.
//! Never probe other hosts for a missing conversation.
use super::*;
use std::collections::BTreeMap;

#[derive(Args)]
pub struct Options {
    /// Owner-only directory outside workspaces. Created on first use.
    #[arg(long)]
    store: PathBuf,
    #[command(subcommand)]
    action: Action,
}

#[derive(clap::Subcommand)]
enum Action {
    /// Register a paired gateway. The first host becomes preferred.
    Add {
        name: String,
        #[arg(long)]
        client: PathBuf,
    },
    /// List live authorized devices and models on each registered host.
    List,
    /// Use this host for new chats. Optionally set its preferred model.
    Prefer {
        name: String,
        #[arg(long)]
        provider: Option<String>,
    },
    /// Forget a host locally. Leaves client files and session pins intact.
    Remove { name: String },
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    preferred: Option<String>,
    hosts: BTreeMap<String, Host>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Host {
    client: PathBuf,
    route: String,
    pub id: String,
    pub provider: Option<Choice>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Choice {
    pub selector: String,
    pub pin: String,
}

fn agent_id(data: &Value) -> Result<&str> {
    data["agent_host"]["id"]
        .as_str()
        .filter(|id| id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .context("gateway does not support agent host selection")
}

impl Host {
    pub fn connect(&self) -> Result<Connection> {
        let conn = Connection::load(&self.client)?;
        ensure!(
            self.route == conn.route,
            "paired destination or trust anchor changed"
        );
        Ok(conn)
    }

    pub fn verify(&self, data: &Value) -> Result<()> {
        ensure!(
            agent_id(data)? == self.id,
            "agent, account or segment changed"
        );
        Ok(())
    }

    fn discover(&self) -> Result<Value> {
        let data = self.connect()?.discover()?;
        self.verify(&data)?;
        Ok(data)
    }
}

pub(super) struct Store {
    dir: PathBuf,
    #[cfg(windows)]
    _pinned: Vec<std::fs::File>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(path)?;
            let meta = fs::symlink_metadata(path)?;
            ensure!(
                meta.is_dir()
                    && meta.uid() == rustix::process::geteuid().as_raw()
                    && meta.mode() & 0o077 == 0,
                "expected an owner-only host directory"
            );
            Ok(Self {
                dir: path.canonicalize()?,
            })
        }
        #[cfg(windows)]
        {
            let dir = symbiote_windows::private_dir(path)?;
            Ok(Self {
                _pinned: symbiote_windows::pin(&dir)?,
                dir,
            })
        }
    }

    fn registry(&self) -> Result<Registry> {
        let path = self.dir.join("hosts.json");
        if !path.try_exists()? {
            return Ok(Registry::default());
        }
        Ok(serde_json::from_reader(
            private_input(&path)?.take(MAX_FRAME as u64),
        )?)
    }

    fn lock(&self) -> Result<std::fs::File> {
        let path = self.dir.join("hosts.lock");
        #[cfg(unix)]
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(path)?;
        #[cfg(windows)]
        let file = symbiote_windows::write_private(&path, false)?;
        file.try_lock().context("host directory busy")?;
        Ok(file)
    }

    fn save(&self, registry: &Registry) -> Result<()> {
        let data = serde_json::to_vec(registry)?;
        ensure!(data.len() <= MAX_FRAME, "host directory full");
        let temp = self.dir.join(uuid::Uuid::new_v4().to_string());
        let mut file = private_output(&temp)?;
        file.write_all(&data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(temp, self.dir.join("hosts.json"))?;
        #[cfg(unix)]
        File::open(&self.dir)?.sync_all()?;
        Ok(())
    }

    fn pin(&self, session: SessionId) -> PathBuf {
        self.dir.join(format!("session-{session}"))
    }

    fn pinned(&self, session: SessionId) -> Result<Option<String>> {
        let path = self.pin(session);
        if !path.try_exists()? {
            return Ok(None);
        }
        let mut id = String::new();
        private_input(&path)?.take(65).read_to_string(&mut id)?;
        ensure!(id.len() == 64, "invalid session pin");
        Ok(Some(id))
    }

    pub fn remember(&self, session: SessionId, agent: &str) -> Result<()> {
        if let Some(id) = self.pinned(session)? {
            ensure!(id == agent, "session belongs to another host");
        } else {
            // Exclusive creation prevents another process from rebinding an ID.
            let mut file = private_output(&self.pin(session))?;
            file.write_all(agent.as_bytes())?;
            file.sync_all()?;
            #[cfg(unix)]
            File::open(&self.dir)?.sync_all()?;
        }
        Ok(())
    }

    pub fn select(&self, name: Option<&str>, session: Option<SessionId>) -> Result<Host> {
        let mut registry = self.registry()?;
        if let Some(session) = session {
            if let Some(id) = self.pinned(session)? {
                return registry
                    .hosts
                    .into_iter()
                    .find(|(alias, host)| host.id == id && name.is_none_or(|n| n == alias))
                    .map(|(_, host)| host)
                    .context("session pinned to a different or removed agent host");
            }
            ensure!(
                name.is_some(),
                "unknown session here, specify its original --host"
            );
        }
        let name = name
            .or(registry.preferred.as_deref())
            .context("select a preferred host")?;
        registry.hosts.remove(name).context("unknown agent host")
    }
}

pub fn run(opts: Options) -> Result<()> {
    let store = Store::open(&opts.store)?;
    let _lock = if matches!(opts.action, Action::List) {
        None
    } else {
        Some(store.lock()?)
    };
    let mut registry = store.registry()?;
    match opts.action {
        Action::Add { name, client } => {
            ensure!(
                (1..=48).contains(&name.len())
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
                "invalid host name"
            );
            ensure!(
                !registry.hosts.contains_key(&name),
                "host name already registered"
            );
            let client = std::path::absolute(client)?;
            let conn = Connection::load(&client)?;
            let data = conn.discover()?;
            ensure!(
                data["agent_host"]["origin"] == conn.origin,
                "unexpected agent origin"
            );
            let id = agent_id(&data)?.to_owned();
            ensure!(
                !registry.hosts.values().any(|h| h.id == id),
                "host already registered"
            );
            if registry.hosts.is_empty() {
                registry.preferred = Some(name.clone());
            }
            registry.hosts.insert(
                name,
                Host {
                    client,
                    id,
                    route: conn.route,
                    provider: None,
                },
            );
        }
        Action::Prefer { name, provider } => {
            let host = registry
                .hosts
                .get_mut(&name)
                .context("unknown agent host")?;
            let data = host.discover()?;
            if let Some(selector) = provider {
                let pin = data["providers"]
                    .as_array()
                    .context("missing providers")?
                    .iter()
                    .find_map(|p| p["choices"].get(&selector)?.as_str())
                    .context("model unavailable or not granted")?;
                host.provider = Some(Choice {
                    selector,
                    pin: pin.into(),
                });
            }
            registry.preferred = Some(name);
        }
        Action::Remove { name } => {
            registry.hosts.remove(&name).context("unknown agent host")?;
            if registry.preferred.as_ref() == Some(&name) {
                registry.preferred = None;
            }
        }
        Action::List => {
            let mut hosts = BTreeMap::new();
            for (name, host) in registry.hosts {
                // Never print credentials, file paths, cached model names or raw errors.
                let item = match host.discover() {
                    Err(_) => json!({"available":false}),
                    Ok(data) => {
                        let preferred = host.provider.filter(|p| {
                            data["providers"].as_array().is_some_and(|list| {
                                list.iter().any(|v| v["choices"][&p.selector] == p.pin)
                            })
                        });
                        json!({"available":true,"preferred_provider":preferred.map(|p|p.selector),
                            "discovery":data})
                    }
                };
                hosts.insert(name, item);
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "preferred":registry.preferred,"hosts":hosts
                }))?
            );
            return Ok(());
        }
    }
    store.save(&registry)?;
    println!("Agent host settings saved.");
    Ok(())
}
