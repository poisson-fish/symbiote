//! Private model state never leaves the machine performing inference.
//! The caller supplies a random per-turn identifier inside the authenticated
//! link. The cache key also binds the caller, pinned profile and original input.
use super::*;
use crate::agent::{ModelRequest, profile::ReplayStore};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Instant,
};

#[derive(Default)]
pub(super) struct ReplayCache(Mutex<HashMap<String, Entry>>);
struct Entry {
    expires: Instant,
    available: Option<ReplayStore>,
}

// One inference owns a turn at a time. An early return (including an invalid
// request or exhausted quota) drops the state instead of consuming a slot.
pub(super) struct Lease {
    cache: Arc<ReplayCache>,
    key: String,
    pub store: ReplayStore,
    retain: bool,
}
impl Lease {
    pub fn preserve(mut self) {
        self.retain = true;
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        let mut entries = self.cache.0.lock().unwrap();
        if self.retain {
            if let Some(entry) = entries.get_mut(&self.key) {
                entry.available = Some(self.store.clone());
                entry.expires = Instant::now() + Duration::from_secs(600);
            }
        } else {
            entries.remove(&self.key);
        }
    }
}

impl ReplayCache {
    pub fn open(
        self: &Arc<Self>,
        scope: impl Serialize,
        turn: Uuid,
        request: &ModelRequest,
    ) -> Result<Lease> {
        ensure!(!turn.is_nil(), "invalid continuation");
        let key = digest(serde_json::to_vec(&(scope, turn, &request.user))?);
        let mut entries = self.0.lock().unwrap();
        let now = Instant::now();
        entries.retain(|_, entry| entry.available.is_none() || now < entry.expires);
        if request.observations.is_empty() {
            ensure!(!entries.contains_key(&key), "turn already started");
            ensure!(
                entries.len() < 128,
                "provider continuation capacity reached"
            );
            entries.insert(
                key.clone(),
                Entry {
                    expires: now,
                    available: Some(ReplayStore::default()),
                },
            );
        }
        let store = entries
            .get_mut(&key)
            .and_then(|e| e.available.take())
            .context("missing, busy or expired continuation")?;
        Ok(Lease {
            cache: self.clone(),
            key,
            store,
            retain: false,
        })
    }
    pub fn expire(&self) {
        self.0
            .lock()
            .unwrap()
            .retain(|_, entry| entry.available.is_none() || Instant::now() < entry.expires);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn continuation_is_scoped_to_the_turn_and_original_user() -> Result<()> {
        let cache = Arc::new(ReplayCache::default());
        let turn = Uuid::new_v4();
        let mut r: ModelRequest = serde_json::from_value(serde_json::json!({
            "instruction":"help","tools":["list"],"user":"one","reply_tokens":64,"observations":[]
        }))?;
        cache.open(("alice", "v1"), turn, &r)?.preserve();
        assert!(cache.open(("alice", "v1"), turn, &r).is_err());
        r.observations
            .push(serde_json::from_value(serde_json::json!({
                "action":{"tool":"list","path":"."},"result":{"result":"denied"}
            }))?);
        let busy = cache.open(("alice", "v1"), turn, &r)?;
        assert!(cache.open(("alice", "v1"), turn, &r).is_err());
        assert!(cache.open(("bob", "v1"), turn, &r).is_err());
        assert!(cache.open(("alice", "v2"), turn, &r).is_err());
        assert!(cache.open(("alice", "v1"), Uuid::new_v4(), &r).is_err());
        r.user = "two".into();
        assert!(cache.open(("alice", "v1"), turn, &r).is_err());
        drop(busy);
        cache.expire();
        r.user = "one".into();
        assert!(cache.open(("alice", "v1"), turn, &r).is_err());
        Ok(())
    }
}
