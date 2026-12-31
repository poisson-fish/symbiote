//! Shared with Nexus via sync-chat.sh. Account settings describe preferences.
//! The agent independently enforces access on every operation.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    Block,
    Ask,
    Task,
    Configured,
    Auto,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    pub reads: Rule,
    pub files: Rule,
    pub tests: Rule,
    pub sandbox: Rule,
    pub host: Rule,
    pub search: Rule,
    pub web: Rule,
    pub preferences: Rule,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Custom {
    pub id: Uuid,
    pub name: String,
    pub revision: u32,
    pub rules: Rules,
}

impl Custom {
    pub fn valid(&self) -> bool {
        use Rule::*;
        let r = &self.rules;
        self.revision > 0
            && !self.id.is_nil()
            && !self.name.is_empty()
            && self.name.len() <= 64
            && self.name.trim() == self.name
            && self
                .name
                .chars()
                .all(|c| c.is_alphanumeric() || " -_.".contains(c))
            && !["read only", "restricted", "unrestricted", "turbo"]
                .contains(&self.name.to_lowercase().as_str())
            && matches!(r.reads, Block | Auto)
            && ![r.files, r.tests, r.search, r.web, r.preferences].contains(&Task)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    // Zero waits for a decision or cancellation without a time limit.
    #[serde(default = "default_approval_seconds")]
    pub approval_timeout_seconds: u32,
    // Zero removes only the per-turn tool count, never other budgets.
    #[serde(default = "default_tool_call_limit")]
    pub tool_call_limit: u32,
    pub version: u32,
    pub default: String,
    pub custom: Vec<Custom>,
}
pub const fn default_tool_call_limit() -> u32 {
    32
}

pub const fn default_approval_seconds() -> u32 {
    5 * 60
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            approval_timeout_seconds: default_approval_seconds(),
            tool_call_limit: default_tool_call_limit(),
            version: 0,
            default: "restricted".into(),
            custom: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Save {
    pub settings: Settings,
    #[serde(default)]
    pub confirm_turbo: bool,
}

impl Save {
    pub fn checked(mut self, old: &Settings) -> Option<Settings> {
        let s = &mut self.settings;
        if s.version != old.version
            || s.custom.len() > 16
            || (s.default == "turbo" && old.default != "turbo" && !self.confirm_turbo)
        {
            return None;
        }
        for (i, p) in s.custom.iter().enumerate() {
            if !p.valid()
                || s.custom[..i]
                    .iter()
                    .any(|q| q.id == p.id || q.name.to_lowercase() == p.name.to_lowercase())
            {
                return None;
            }
            match old.custom.iter().find(|q| q.id == p.id) {
                Some(q) if p != q && q.revision.checked_add(1) != Some(p.revision) => return None,
                None if p.revision != 1 => return None,
                _ => (),
            }
        }
        if !matches!(
            s.default.as_str(),
            "read_only" | "restricted" | "unrestricted" | "turbo"
        ) && !s.custom.iter().any(|p| p.id.to_string() == s.default)
        {
            return None;
        }
        s.version = s.version.checked_add(1)?;
        Some(self.settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn older_accounts_get_five_minutes_and_zero_round_trips() {
        let mut settings: Settings =
            serde_json::from_str(r#"{"version":1,"default":"restricted","custom":[]}"#).unwrap();
        assert_eq!(settings.approval_timeout_seconds, 300);
        assert_eq!(settings.tool_call_limit, 32);
        assert_eq!(Settings::default().tool_call_limit, 32);
        settings.tool_call_limit = 0;
        settings.approval_timeout_seconds = 0;
        let saved: Settings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(saved.approval_timeout_seconds, 0);
        assert_eq!(saved.tool_call_limit, 0);
        for invalid in ["-1", "1.5", "4294967296", "null"] {
            let raw = format!(
                r#"{{"version":0,"default":"restricted","custom":[],"tool_call_limit":{invalid}}}"#
            );
            assert!(serde_json::from_str::<Settings>(&raw).is_err());
        }
    }

    #[test]
    fn default_needs_confirmation_and_revision() {
        let old = Settings::default();
        let save = |confirm_turbo| Save {
            settings: Settings {
                default: "turbo".into(),
                ..old.clone()
            },
            confirm_turbo,
        };
        assert!(save(false).checked(&old).is_none());
        let new = save(true).checked(&old).unwrap();
        assert!(save(true).checked(&new).is_none());
    }
}
