//! Untrusted model suggestions and the stricter, separately reviewed selection.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

pub(crate) fn permitted(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !name.is_empty()
        && !name.starts_with('.')
        && !name.contains(['\\', ':'])
        && !name.chars().any(char::is_control)
        && !matches!(
            lower.as_str(),
            "id_rsa" | "id_ed25519" | "id_ecdsa" | "id_dsa"
        )
        && !["secret", "credential", "password", "token", "private_key"]
            .iter()
            .any(|word| lower.contains(word))
        && ![
            ".key", ".pem", ".p12", ".pfx", ".env", ".sqlite", ".sqlite3", ".db",
        ]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
}

fn unsafe_display(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061c}'|'\u{200b}'..='\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
}

pub(crate) fn display_label(s: &str) -> Result<&str> {
    let s = s.trim();
    ensure!(
        (1..=80).contains(&s.chars().count()) && !s.chars().any(unsafe_display),
        "invalid name"
    );
    Ok(s)
}

pub(crate) fn validate_folder_name(name: &str) -> Result<()> {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let device = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|n| {
            matches!(
                n,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    });
    ensure!(
        name.trim() == name
            && display_label(name).is_ok()
            && permitted(name)
            && !name.ends_with('.')
            && !name.contains(['/', '<', '>', '"', '|', '?', '*'])
            && !device,
        "Choose a valid, unprotected folder name of up to 80 characters"
    );
    Ok(())
}

pub(crate) fn valid_task(task: &str) -> bool {
    !task.trim().is_empty() && task.len() <= super::MAX_PROMPT && !task.contains('\0')
}

fn lower_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(crate) fn valid_binding(value: &str) -> bool {
    value.len() == 32 && lower_hex(value)
}

// Protocol-only builds have no UUID dependency. Accept only the canonical
// spelling used by Nexus, never alternate encodings of the same selector.
pub(crate) fn remote_selector(selector: &str) -> Result<(&str, Option<&str>)> {
    let Some(rest) = selector.strip_prefix("nexus/") else {
        anyhow::bail!("invalid machine selector")
    };
    let (id, binding) = rest
        .split_once('/')
        .map_or((rest, None), |(id, b)| (id, Some(b)));
    ensure!(
        id.len() == 36
            && id.split('-').map(str::len).eq([8, 4, 4, 4, 12])
            && id.split('-').all(lower_hex)
            && id.bytes().any(|b| !matches!(b, b'0' | b'-'))
            && binding.is_none_or(valid_binding),
        "invalid worker selector"
    );
    Ok((id, binding))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FolderProposal {
    #[serde(default)]
    pub parent: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl FolderProposal {
    pub fn validate(&self) -> Result<()> {
        validate_folder_name(&self.name)?;
        if let Some(label) = &self.label {
            ensure!(display_label(label)? == label, "invalid label");
        }
        ensure!(self.parent.len() <= 512, "invalid parent");
        if !self.parent.is_empty() {
            for part in self.parent.split('/') {
                validate_folder_name(part)?;
            }
        }
        Ok(())
    }
}

// Agent input can never express host access, including nested in a folder.
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct SuggestPermissions {
    pub patch: bool,
    pub test: bool,
}

#[cfg(any(feature = "gateway", feature = "client"))]
pub use review::*;

#[cfg(any(feature = "gateway", feature = "client"))]
mod review {
    use super::*;
    use crate::protocol::Tool;
    use anyhow::Context;
    use uuid::Uuid;

    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    #[serde(deny_unknown_fields)]
    pub struct ProviderIdentity {
        pub publisher: Uuid,
        pub profile: String,
        pub revision: String,
    }

    #[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
    #[serde(deny_unknown_fields)]
    pub struct HandoffPermissions {
        pub patch: bool,
        pub test: bool,
        pub host: bool,
    }

    impl HandoffPermissions {
        pub fn intersect(self, other: Self) -> Self {
            Self {
                patch: self.patch && other.patch,
                test: self.test && other.test,
                host: self.host && other.host,
            }
        }
    }

    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    #[serde(deny_unknown_fields)]
    pub struct HandoffWorkspace {
        pub binding: String,
        pub label: String,
        pub permissions: HandoffPermissions,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    #[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
    pub enum WorkspaceChoice {
        Existing { binding: String },
        NewFolder(FolderProposal),
    }

    // The decision cannot supply a different provider, machine, actor or call.
    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    #[serde(deny_unknown_fields)]
    pub struct HandoffConfig {
        pub task: String,
        pub workspace: WorkspaceChoice,
        pub permissions: HandoffPermissions,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    #[serde(deny_unknown_fields)]
    pub struct HandoffReview {
        pub machine: Uuid,
        pub machine_label: String,
        pub provider: ProviderIdentity,
        pub workspaces: Vec<HandoffWorkspace>,
        pub new_folder: Option<HandoffPermissions>,
        pub suggested: HandoffConfig,
    }

    impl HandoffReview {
        pub fn propose(
            action: &Tool,
            machine: Uuid,
            machine_label: String,
            provider: ProviderIdentity,
            workspaces: Vec<HandoffWorkspace>,
            new_folder: Option<HandoffPermissions>,
        ) -> Result<Self> {
            action.validate()?;
            let Tool::SpawnAgent {
                task,
                worker: Some(worker),
                new_folder: folder,
                permissions,
            } = action
            else {
                anyhow::bail!("missing remote proposal")
            };
            let (selector, binding) = remote_selector(worker)?;
            ensure!(
                machine.to_string() == selector && display_label(&machine_label)? == machine_label,
                "invalid destination"
            );
            ensure!(
                !provider.publisher.is_nil()
                    && provider.profile.starts_with("web-")
                    && provider.profile.len() <= 48
                    && provider
                        .profile
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                    && provider.revision.len() == 64
                    && lower_hex(&provider.revision),
                "invalid provider identity"
            );
            ensure!(workspaces.len() <= 32, "too many workspaces");
            for (i, w) in workspaces.iter().enumerate() {
                ensure!(
                    valid_binding(&w.binding)
                        && display_label(&w.label)? == w.label
                        && !workspaces[..i].iter().any(|p| p.binding == w.binding),
                    "invalid workspace"
                );
            }
            let workspace = match (binding, folder) {
                (Some(id), None) => WorkspaceChoice::Existing { binding: id.into() },
                (None, Some(folder)) => WorkspaceChoice::NewFolder(*folder.clone()),
                _ => anyhow::bail!("invalid workspace choice"),
            };
            let hints = permissions.unwrap_or_default();
            let suggested = HandoffConfig {
                task: task.clone(),
                permissions: workspace.supported(&workspaces, new_folder)?.intersect(
                    HandoffPermissions {
                        patch: hints.patch,
                        test: hints.test,
                        host: false,
                    },
                ),
                workspace,
            };
            suggested.validate_for(&workspaces, new_folder)?;
            Ok(Self {
                machine,
                machine_label,
                provider,
                workspaces,
                new_folder,
                suggested,
            })
        }

        pub fn validate(&self, config: &HandoffConfig) -> Result<()> {
            config.validate_for(&self.workspaces, self.new_folder)
        }
    }

    impl WorkspaceChoice {
        fn supported(
            &self,
            workspaces: &[HandoffWorkspace],
            new_folder: Option<HandoffPermissions>,
        ) -> Result<HandoffPermissions> {
            match self {
                Self::Existing { binding } => workspaces
                    .iter()
                    .find(|w| &w.binding == binding)
                    .map(|w| w.permissions)
                    .context("workspace unavailable"),
                Self::NewFolder(folder) => {
                    folder.validate()?;
                    new_folder.context("new folders unavailable")
                }
            }
        }
    }

    impl HandoffConfig {
        /// Recheck against fresh destination options before attaching or admitting.
        pub fn validate_for(
            &self,
            workspaces: &[HandoffWorkspace],
            new_folder: Option<HandoffPermissions>,
        ) -> Result<()> {
            ensure!(
                valid_task(&self.task)
                    && !self
                        .task
                        .chars()
                        .any(|c| c != '\n' && c != '\t' && unsafe_display(c)),
                "invalid handoff task"
            );
            ensure!(
                self.workspace
                    .supported(workspaces, new_folder)?
                    .intersect(self.permissions)
                    == self.permissions,
                "permission unavailable"
            );
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(any(feature = "gateway", feature = "client"))]
    use super::*;
    use crate::protocol::Tool;
    use serde_json::{Value, json};

    const MACHINE: &str = "nexus/00000000-0000-0000-0000-000000000001";

    #[test]
    fn remote_spawns_require_one_target_and_never_accept_host_suggestions() {
        let valid = |args: Value| {
            let mut tool = json!({"tool":"spawn_agent","task":"review"});
            tool.as_object_mut()
                .unwrap()
                .extend(args.as_object().unwrap().clone());
            serde_json::from_value::<Tool>(tool).is_ok_and(|t| t.validate().is_ok())
        };
        let worker = format!("{MACHINE}/{}", "b".repeat(32));
        let folder = json!({"parent":"Projects/code","name":"new","label":"Demo"});
        assert!(valid(json!({})));
        assert!(valid(json!({"worker":"local"})));
        assert!(valid(json!({"worker":worker})));
        assert!(valid(
            json!({"worker":MACHINE,"new_folder":folder,"permissions":{"patch":true,"test":true}})
        ));
        for args in [
            json!({"worker":MACHINE}),
            json!({"worker":worker,"new_folder":folder}),
            json!({"worker":"nexus/not-a-machine","new_folder":folder}),
            json!({"worker":"local","new_folder":folder}),
            json!({"permissions":{"test":true}}),
            json!({"worker":worker,"permissions":{"host":true}}),
            json!({"worker":worker,"permissions":{"execution":"host"}}),
            json!({"worker":MACHINE,"new_folder":{"name":"new","permissions":{"host":true}}}),
            json!({"worker":MACHINE,"new_folder":{"name":"new","label":"\u{202e}label"}}),
        ] {
            assert!(!valid(args.clone()), "{args}");
        }
        for parent in [
            "../outside",
            "a/../b",
            "a//b",
            "a/b/",
            "/absolute",
            "C:\\root",
            ".ssh",
            "private_key",
            "secret",
            "token-store",
        ] {
            assert!(!valid(
                json!({"worker":MACHINE,"new_folder":{"parent":parent,"name":"new"}})
            ));
        }
    }

    #[cfg(any(feature = "gateway", feature = "client"))]
    #[test]
    fn suggestions_never_elevate_and_choices_are_limited_to_verified_options() -> Result<()> {
        let all = HandoffPermissions {
            patch: true,
            test: true,
            host: true,
        };
        let binding = "f".repeat(32);
        let existing = HandoffWorkspace {
            binding: binding.clone(),
            label: "Existing".into(),
            permissions: HandoffPermissions {
                patch: true,
                ..Default::default()
            },
        };
        let machine = MACHINE[6..].parse()?;
        let provider = ProviderIdentity {
            publisher: machine,
            profile: "web-shared".into(),
            revision: "0".repeat(64),
        };
        let mut action =
            json!({"tool":"spawn_agent","worker":format!("{MACHINE}/{binding}"),"task":"Review"});
        let propose = |v: Value| {
            HandoffReview::propose(
                &serde_json::from_value(v)?,
                machine,
                "Laptop".into(),
                provider.clone(),
                vec![existing.clone()],
                Some(all),
            )
        };
        let plain = propose(action.clone())?;
        assert_eq!(plain.suggested.permissions, HandoffPermissions::default());
        action["permissions"] = json!({"patch":true,"test":true});
        let r = propose(action.clone())?;
        assert_eq!(r.suggested.permissions, existing.permissions);
        let mut config = r.suggested.clone();
        config.permissions.host = true;
        assert!(r.validate(&config).is_err());
        config.permissions.host = false;
        config.workspace = WorkspaceChoice::Existing {
            binding: "a".repeat(32),
        };
        assert!(r.validate(&config).is_err());
        action["worker"] = json!(MACHINE);
        action["new_folder"] = json!({"name":"project"});
        let new = propose(action)?;
        assert_eq!(
            new.suggested.permissions,
            HandoffPermissions {
                patch: true,
                test: true,
                host: false
            }
        );
        let mut choice = new.suggested;
        choice.permissions.host = true;
        r.validate(&choice)?;
        choice.task.clear();
        assert!(r.validate(&choice).is_err());
        Ok(())
    }
}
