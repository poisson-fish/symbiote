//! Per-binding limits. Never revoke the read/history grants used to open a
//! conversation just because a worker may no longer make a particular call.
use super::*;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeSet;

pub(super) const WEB: [&str; 3] = ["web_search", "fetch_page", "browser"];

// General approval can authorize host commands, transfers and edits. An
// owner enabling a web tool only needs to review external disclosures.
pub(super) fn can_approve(rights: &state::Rights, tool: &str) -> bool {
    rights.contains("approve") || (WEB.contains(&tool) && rights.contains("approve-web"))
}

const TOOLS: &[&str] = &[
    "list",
    "read",
    "search",
    "grep",
    "patch",
    "create",
    "test",
    "range",
    "shell",
    "powershell",
    "sandbox",
    "edit_prompt",
    "inspect",
    "terminal",
    "desktop",
    "transfer",
];

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Policy {
    pub enabled: bool,
    disabled: BTreeSet<String>,
    // Web disclosure is opt-in. Individual account and model grants still apply.
    web: BTreeSet<String>,
}

impl Policy {
    pub fn load(db: &Connection, binding: &str) -> Result<Self> {
        let raw: Option<String> = db
            .query_row(
                "SELECT policy FROM workspace_tools WHERE binding=?",
                [binding],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(raw) = raw {
            return Ok(serde_json::from_str(&raw)?);
        }
        // Preserve existing CLI-managed web grants on upgrade. New folders
        // have none, even when a sibling already uses the machine's key.
        let web = db
            .prepare(
                "SELECT DISTINCT permission FROM grants JOIN workspaces ON name=worker
             WHERE binding=? AND permission IN ('web_search','fetch_page','browser')",
            )?
            .query_map([binding], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self {
            enabled: true,
            disabled: BTreeSet::new(),
            web,
        })
    }

    pub fn disabled_runners(&self) -> Vec<String> {
        self.disabled
            .iter()
            .filter(|t| t.starts_with("runner:"))
            .cloned()
            .collect()
    }

    pub fn allows(&self, name: &str) -> bool {
        if crate::protocol::AGENT_TOOLS.contains(&name) {
            return self.enabled && (name != "inspect_worker" || self.allows("inspect"));
        }
        if name == "edit_lines" {
            return self.allows("patch") && self.allows("read");
        }
        if !self.enabled || self.disabled.contains(name) {
            return false;
        }
        if name.starts_with("runner:") {
            return !self.disabled.contains("test");
        }
        TOOLS.contains(&name) || self.web.contains(name)
    }

    pub fn save(&self, tx: &rusqlite::Transaction<'_>, binding: &str, worker: &str) -> Result<()> {
        ensure!(
            self.disabled.len() <= TOOLS.len() + 8
                && self.disabled.iter().all(|t| TOOLS.contains(&t.as_str())
                    || t.strip_prefix("runner:").is_some_and(|id| name(id).is_ok()))
                && self.web.iter().all(|t| WEB.contains(&t.as_str())),
            "Unknown tool"
        );
        let old = Self::load(tx, binding)?;
        // A workspace switch never grants a member access. Only an explicit
        // web opt-in adds the owner's disclosure and review permissions.
        // Ensure grants for every enabled web tool so saving also repairs any
        // previously partial/revoked owner grants.
        for tool in &self.web {
            for right in [tool.as_str(), "approve-web", "output"] {
                tx.execute(
                    "INSERT OR IGNORE INTO grants SELECT name,'lab',?,? FROM accounts WHERE owner",
                    params![worker, right],
                )?;
            }
        }
        for tool in old.web.difference(&self.web) {
            tx.execute(
                "DELETE FROM grants WHERE worker=? AND segment='lab' AND permission=?
                 AND actor IN (SELECT name FROM accounts WHERE owner)",
                params![worker, tool],
            )?;
        }
        if self.web.is_empty() {
            tx.execute(
                "DELETE FROM grants WHERE worker=? AND segment='lab' AND permission='approve-web'
                 AND actor IN (SELECT name FROM accounts WHERE owner)",
                [worker],
            )?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO workspace_tools(binding,policy) VALUES(?,?)",
            params![binding, serde_json::to_string(self)?],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tool_limits_follow_the_binding_and_preserve_grants() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut db = state::init(&temp.path().canonicalize()?)?;
        db.execute_batch(
            "INSERT INTO accounts(name,uid,owner) VALUES('alex','owner',1),('sam','member',0);
             INSERT INTO workers(name,fingerprint,cert) VALUES('host','pin',x'00');
             INSERT INTO workspaces(name,machine,binding,root,label) VALUES
                ('project','host','first','root1','Project'),('notes','host','second','root2','Notes');
             INSERT INTO grants VALUES ('sam','lab','project','member'),('sam','lab','project','discover'),
                ('sam','lab','project','read'),('sam','lab','project','history');"
        )?;
        workspaces::grant_owner(&db, "project")?;
        workspaces::grant_owner(&db, "notes")?;
        let default = Policy::load(&db, "first")?;
        assert!(TOOLS.iter().all(|t| default.allows(t)));
        assert!(WEB.iter().all(|t| !default.allows(t)));

        let mut policy: Policy = serde_json::from_value(json!({
            "enabled":true, "disabled":["test","list","patch","range","terminal"], "web":["web_search"]
        }))?;
        let tx = db.transaction()?;
        policy.save(&tx, "first", "project")?;
        tx.commit()?;
        let reloaded = Policy::load(&db, "first")?;
        assert!(reloaded.allows("create") && reloaded.allows("web_search"));
        assert!(!reloaded.allows("runner:ci") && !reloaded.allows("patch"));
        assert!(!reloaded.allows("edit_lines"));
        assert!(
            !reloaded.allows("list") && !reloaded.allows("range") && !reloaded.allows("terminal")
        );
        assert!(Policy::load(&db, "second")? == default);
        let owner = state::rights(&db, "alex", "lab", "project")?;
        assert!(
            ["approve-web", "output", "web_search"]
                .iter()
                .all(|t| owner.contains(*t))
        );
        assert!(can_approve(&owner, "web_search"));
        assert!(TOOLS.iter().all(|t| !can_approve(&owner, t)));
        assert!(!state::rights(&db, "sam", "lab", "project")?.contains("web_search"));

        // Re-saving when web_search is already enabled repairs missing owner grants
        // without ever granting non-owner members.
        db.execute(
            "DELETE FROM grants WHERE actor='alex' AND worker='project' AND permission IN ('approve-web','output')",
            [],
        )?;
        let tx = db.transaction()?;
        policy.save(&tx, "first", "project")?;
        tx.commit()?;
        let healed = state::rights(&db, "alex", "lab", "project")?;
        assert!(
            ["approve-web", "output", "web_search"]
                .iter()
                .all(|t| healed.contains(*t))
        );
        assert!(!state::rights(&db, "sam", "lab", "project")?.contains("web_search"));

        policy.enabled = false;
        let tx = db.transaction()?;
        policy.save(&tx, "first", "project")?;
        tx.commit()?;
        let off = Policy::load(&db, "first")?;
        assert!(TOOLS.iter().chain(&WEB).all(|t| !off.allows(t)));
        assert_eq!(state::rights(&db, "alex", "lab", "project")?, owner);
        policy.disabled.insert("invented".into());
        let tx = db.transaction()?;
        assert!(policy.save(&tx, "first", "project").is_err());
        tx.rollback()?;
        db.execute("DELETE FROM workspaces WHERE binding='first'", [])?;
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM workspace_tools", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
        Ok(())
    }
}
