//! `plugin.toml`: what a plugin is, which hooks it takes and which tools it adds.
//!
//! Everything the model could be shown (tool names, descriptions, schemas) is declared
//! here, statically, so the app can list a plugin's reach before the user enables it and
//! so the tool list that opens a conversation never depends on a running process.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use crate::scopes::{Capabilities, Permissions};
use plugin_api::{Inactive, InactiveCode, PackInfo};
use semver::{Version, VersionReq};
use serde::Deserialize;
use serde_json::Value;

/// The protocol version this build speaks.
pub const PROTOCOL: u32 = 1;

/// Longest name of a plugin, and of one of its tools.
const NAME_MAX: usize = 32;
/// Most tools one plugin may add.
pub const TOOLS_MAX: usize = 8;
/// Longest tool description, in characters.
const DESCRIPTION_MAX: usize = 1000;
/// Longest manifest file read.
const FILE_MAX: u64 = 64 * 1024;
/// Per-call timeout when the manifest names none, and the most it may name.
const TIMEOUT_DEFAULT_MS: u64 = 1000;
const TIMEOUT_MAX_MS: u64 = 5000;
pub use plugin_api::{Audience, Hook, TOOL_SEP};

/// A tool the plugin adds.
#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    /// The name inside the plugin; the model sees `<plugin>__<name>`.
    pub name: String,
    pub description: String,
    /// A JSON Schema of the arguments, an object schema.
    pub parameters: Value,
    pub audience: Audience,
}

/// A validated manifest.
#[derive(Debug, Clone, PartialEq)]
pub struct Manifest {
    /// Empty only for unrestricted manifests.
    pub packs: BTreeMap<String, Option<VersionReq>>,
    pub requires_app: Option<VersionReq>,
    pub extension_versions: Vec<u16>,
    pub extension: Option<String>,
    share_extension: bool,
    pub(crate) approval_revision: u64,
    /// New on manifest edits or reapproval, for deferred effects.
    pub(crate) instance: u64,
    pub channel_members: bool,
    pub state_version: Option<u16>,
    pub(crate) permissions: Permissions,
    pub(crate) capabilities: Capabilities,
    pub(crate) actors: Vec<plugin_api::Guest>,
    pub name: String,
    pub version: String,
    pub description: String,
    /// The program and its arguments, run with the plugin's folder as working directory.
    pub command: Vec<String>,
    pub hooks: Vec<Hook>,
    pub timeout: Duration,
    pub tools: Vec<Tool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTool {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    parameters: Option<toml::Table>,
    #[serde(default)]
    audience: Audience,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Packs {
    Names(Vec<String>),
    Releases(BTreeMap<String, String>),
}

fn requirement(text: &str) -> Result<VersionReq, String> {
    VersionReq::parse(text).map_err(|e| format!("invalid version requirement {text:?}: {e}"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    description: String,
    protocol: u32,
    packs: Option<Packs>,
    requires_app: Option<String>,
    extension_versions: Option<Vec<u16>>,
    extension: Option<String>,
    #[serde(default)]
    channel_members: bool,
    state_version: Option<u16>,
    #[serde(default)]
    permissions: Permissions,
    #[serde(default)]
    capabilities: Capabilities,
    #[serde(default)]
    actors: Vec<plugin_api::Guest>,
    command: Vec<String>,
    #[serde(default)]
    hooks: Vec<Hook>,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(default)]
    tools: Vec<RawTool>,
}

/// Lower-case letters and digits, and `-` inside a plugin's name.
pub(crate) fn plugin_name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= NAME_MAX
        && s.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Lower-case letters, digits and `_` inside a tool's name; no `__`, which is the separator.
fn tool_name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= NAME_MAX
        && s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !s.contains(TOOL_SEP)
        && !s.ends_with('_')
}

impl Manifest {
    /// Read and validate `<dir>/plugin.toml`. The folder's name must be the plugin's name.
    pub fn load(dir: &Path) -> Result<Self, String> {
        let file = dir.join("plugin.toml");
        let meta = std::fs::metadata(&file).map_err(|e| format!("plugin.toml: {e}"))?;
        if meta.len() > FILE_MAX {
            return Err("plugin.toml is too large".into());
        }
        let text = std::fs::read_to_string(&file).map_err(|e| format!("plugin.toml: {e}"))?;
        let folder = dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
        Self::parse(&text, folder)
    }

    /// Validate manifest text found in a folder called `folder`.
    pub fn parse(text: &str, folder: &str) -> Result<Self, String> {
        let raw: Raw = toml::from_str(text).map_err(|e| format!("plugin.toml: {e}"))?;
        if !plugin_name_ok(&raw.name) {
            return Err(format!(
                "name `{}` must be 1 to {NAME_MAX} characters: a-z, 0-9 and `-`",
                raw.name
            ));
        }
        if raw.name != folder {
            return Err(format!(
                "name `{}` must equal the folder name `{folder}`",
                raw.name
            ));
        }
        if raw.protocol != PROTOCOL {
            return Err(format!(
                "protocol {} is not supported (expected {PROTOCOL})",
                raw.protocol
            ));
        }
        let permissions = raw.permissions.checked(&raw.capabilities, &raw.actors)?;
        let requires_app = raw.requires_app.as_deref().map(requirement).transpose()?;
        let mut packs = BTreeMap::new();
        if let Some(spec) = raw.packs {
            match spec {
                Packs::Names(names) => packs.extend(names.into_iter().map(|name| (name, None))),
                Packs::Releases(ranges) => {
                    for (name, range) in ranges {
                        packs.insert(name, Some(requirement(&range)?));
                    }
                }
            }
            if packs.is_empty() || packs.keys().any(|p| p.is_empty() || p != p.trim()) {
                return Err("packs must contain one or more exact pack names".into());
            }
        }
        if let Some(versions) = &raw.extension_versions
            && (raw.extension.is_none() || versions.is_empty() || versions.contains(&0))
        {
            return Err(
                "extension_versions needs an extension and positive schema versions".into(),
            );
        }
        if raw
            .extension
            .as_deref()
            .is_some_and(|name| !plugin_name_ok(name))
        {
            return Err("invalid extension namespace".into());
        }
        if raw.command.is_empty() || raw.command.iter().any(|a| a.is_empty() || a.len() > 512) {
            return Err("command must be a non-empty list of non-empty strings".into());
        }
        if raw.tools.len() > TOOLS_MAX {
            return Err(format!("at most {TOOLS_MAX} tools"));
        }
        let mut hooks = raw.hooks;
        hooks.sort();
        hooks.dedup();
        let mut tools = Vec::new();
        for t in raw.tools {
            if !tool_name_ok(&t.name) {
                return Err(format!(
                    "tool name `{}` must be 1 to {NAME_MAX} characters: a-z, 0-9 and `_`, starting with a letter, no `{TOOL_SEP}`",
                    t.name
                ));
            }
            if tools.iter().any(|x: &Tool| x.name == t.name) {
                return Err(format!("tool `{}` is declared twice", t.name));
            }
            if t.description.trim().is_empty() || t.description.chars().count() > DESCRIPTION_MAX {
                return Err(format!(
                    "tool `{}` needs a description of at most {DESCRIPTION_MAX} characters",
                    t.name
                ));
            }
            let mut parameters = match t.parameters {
                Some(table) => serde_json::to_value(table).map_err(|e| e.to_string())?,
                None => serde_json::json!({}),
            };
            let obj = parameters
                .as_object_mut()
                .ok_or("parameters must be a table")?;
            match obj.get("type").and_then(Value::as_str) {
                None | Some("object") => {}
                Some(_) => {
                    return Err(format!(
                        "tool `{}`: parameters must be an object schema",
                        t.name
                    ));
                }
            }
            obj.insert("type".into(), "object".into());
            obj.entry("properties")
                .or_insert_with(|| serde_json::json!({}));
            tools.push(Tool {
                name: t.name,
                description: t.description,
                parameters,
                audience: t.audience,
            });
        }
        if raw.state_version.is_some()
            && (raw.state_version == Some(0)
                || (tools.is_empty()
                    && permissions.events.is_empty()
                    && !hooks
                        .iter()
                        .any(|h| matches!(h, Hook::Prompt | Hook::ToolResult))))
        {
            return Err(
                "state_version needs a positive version and an event, request hook or tool".into(),
            );
        }
        let timeout_ms = raw
            .timeout_ms
            .unwrap_or(TIMEOUT_DEFAULT_MS)
            .clamp(50, TIMEOUT_MAX_MS);
        Ok(Self {
            packs,
            requires_app,
            extension_versions: raw.extension_versions.unwrap_or_default(),
            extension: raw.extension,
            share_extension: true,
            approval_revision: 0,
            instance: 0,
            channel_members: raw.channel_members,
            state_version: raw.state_version,
            permissions,
            capabilities: raw.capabilities,
            actors: raw.actors,
            name: raw.name,
            version: raw.version,
            description: raw.description,
            command: raw.command,
            hooks,
            timeout: Duration::from_millis(timeout_ms),
            tools,
        })
    }

    /// The same decision drives Settings, discovery, hooks and direct dispatch.
    /// A name-only allowlist accepts old corpora with no comparable release.
    pub fn inactive(&self, app: &str, pack: Option<&PackInfo>) -> Option<Inactive> {
        if let Some(required) = self.capabilities.missing() {
            return Some(Inactive {
                code: InactiveCode::Capability,
                subject: String::new(),
                required,
                actual: None,
            });
        }
        let matches = |req: &VersionReq, release: &str| {
            Version::parse(release.trim()).is_ok_and(|v| req.matches(&v))
        };
        if let Some(req) = &self.requires_app
            && !matches(req, app)
        {
            return Some(Inactive {
                code: InactiveCode::App,
                subject: String::new(),
                required: req.to_string(),
                actual: Some(app.into()),
            });
        }
        let Some(pack) = pack else {
            return Some(Inactive {
                code: InactiveCode::NoPack,
                subject: String::new(),
                required: String::new(),
                actual: None,
            });
        };
        if !self.packs.is_empty() {
            let Some(req) = self.packs.get(&pack.name) else {
                let names = self
                    .packs
                    .keys()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(", ");
                return Some(Inactive {
                    code: InactiveCode::Pack,
                    subject: String::new(),
                    required: names,
                    actual: Some(pack.name.clone()),
                });
            };
            if let Some(req) = req
                && !matches(req, &pack.version)
            {
                return Some(Inactive {
                    code: InactiveCode::PackVersion,
                    subject: pack.name.clone(),
                    required: req.to_string(),
                    actual: Some(pack.version.clone()).filter(|v| !v.trim().is_empty()),
                });
            }
        }
        if let Some(namespace) = &self.extension
            && !self.extension_versions.is_empty()
        {
            let current = pack.extensions.get(namespace);
            if !current.is_some_and(|v| self.extension_versions.contains(v)) {
                return Some(Inactive {
                    code: InactiveCode::Extension,
                    subject: namespace.clone(),
                    required: self
                        .extension_versions
                        .iter()
                        .map(u16::to_string)
                        .collect::<Vec<_>>()
                        .join(", "),
                    actual: current.map(u16::to_string),
                });
            }
        }
        None
    }

    /// Each tool grant covers one local name and its declared audience.
    fn tool_scope(t: &Tool) -> String {
        let audience = match t.audience {
            Audience::All => "all",
            Audience::Host => "host",
            Audience::Persons => "persons",
        };
        format!("tool:{}:{audience}", t.name)
    }

    pub fn requested(&self) -> Vec<String> {
        let mut scopes: Vec<_> = self
            .hooks
            .iter()
            .map(|h| format!("hook:{}", h.name()))
            .collect();
        scopes.extend(self.tools.iter().map(Self::tool_scope));
        scopes.extend(self.permissions.scopes());
        if self.share_extension
            && let Some(ns) = &self.extension
        {
            scopes.push(format!("extension:{ns}"));
        }
        if self.channel_members {
            scopes.push("channel_members".into());
        }
        if self.state_version.is_some() {
            scopes.push("save_state".into());
        }
        scopes
    }

    /// Only this reduced manifest may enter the dispatcher or a child process.
    pub(crate) fn restricted(&self, grants: &std::collections::BTreeSet<String>) -> Self {
        let mut m = self.clone();
        m.permissions.restrict(grants);
        m.hooks
            .retain(|h| grants.contains(&format!("hook:{}", h.name())));
        m.tools.retain(|t| grants.contains(&Self::tool_scope(t)));
        m.share_extension = self
            .extension
            .as_ref()
            .is_some_and(|ns| grants.contains(&format!("extension:{ns}")));
        m.channel_members &= grants.contains("channel_members");
        if !grants.contains("save_state") {
            m.state_version = None;
        }
        m
    }

    pub(crate) fn context(&self, context: &dyn plugin_api::Context) -> Value {
        let mut fields = context.fields(self.extension.as_deref().filter(|_| self.share_extension));
        if !self.channel_members
            && let Some(channel) = fields.get_mut("channel").and_then(Value::as_object_mut)
        {
            channel.remove("persons");
        }
        fields
    }

    pub fn takes(&self, hook: Hook) -> bool {
        self.hooks.contains(&hook)
    }

    /// Whether the plugin is ever consulted: it takes a hook or adds a tool.
    pub fn is_empty(&self) -> bool {
        self.hooks.is_empty() && self.tools.is_empty() && self.permissions.events.is_empty()
    }

    /// The tool as the model names it.
    pub fn full_name(&self, tool: &Tool) -> String {
        format!("{}{TOOL_SEP}{}", self.name, tool.name)
    }

    /// The program to run. A first word with a path separator is a file in the plugin's
    /// folder (never outside it); any other is looked up on `PATH`.
    pub fn program(&self, dir: &Path) -> Result<PathBuf, String> {
        let first = &self.command[0];
        if !first.contains('/') && !first.contains('\\') {
            return Ok(PathBuf::from(first));
        }
        let rel = Path::new(first);
        // `has_root`: on Windows `\x` is not absolute (no drive) but joins to the drive's root.
        if rel.is_absolute()
            || rel.has_root()
            || rel
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::Prefix(_)))
        {
            return Err("command must stay inside the plugin folder".into());
        }
        Ok(dir.join(rel))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"
name = "dice"
version = "0.1.0"
protocol = 1
command = ["python3", "dice.py"]
hooks = ["prompt", "message", "prompt"]
timeout_ms = 99999

[[tools]]
name = "roll"
description = "Roll dice."
[tools.parameters.properties.sides]
type = "integer"
"#;

    #[test]
    fn parses_and_clamps() {
        let m = Manifest::parse(GOOD, "dice").unwrap();
        assert_eq!(m.hooks, vec![Hook::Prompt, Hook::Message]);
        assert_eq!(m.timeout, Duration::from_millis(TIMEOUT_MAX_MS));
        assert_eq!(m.full_name(&m.tools[0]), "dice__roll");
        assert_eq!(m.tools[0].parameters["type"], "object");
        assert_eq!(
            m.tools[0].parameters["properties"]["sides"]["type"],
            "integer"
        );
    }

    #[test]
    fn rejects_bad_manifests() {
        let bad = |t: &str, folder: &str| Manifest::parse(t, folder).unwrap_err();
        assert!(bad(GOOD, "other").contains("folder"));
        assert!(bad(&GOOD.replace("protocol = 1", "protocol = 3"), "dice").contains("protocol"));
        assert!(bad(&GOOD.replace("\"roll\"", "\"a__b\""), "dice").contains("tool name"));
        assert!(
            bad(&GOOD.replace("hooks = [", "hooks = [\"nope\", "), "dice").contains("plugin.toml")
        );
        assert!(
            bad(
                &GOOD.replace("command = [\"python3\", \"dice.py\"]", "command = []"),
                "dice"
            )
            .contains("command")
        );
        assert!(bad(&GOOD.replace("name = \"dice\"", "name = \"Dice\""), "Dice").contains("name"));
    }

    #[test]
    fn validates_hooks_and_scope() {
        let live = GOOD
            .replace("message", "message_delta")
            .replace("prompt\"]", "prompt\", \"turn\", \"history\"]");
        let scoped = format!("packs = ['toy']\nextension = 'voice'\n{live}");
        let m = Manifest::parse(&scoped, "dice").unwrap();
        let mut pack = PackInfo {
            name: "toy".into(),
            ..Default::default()
        };
        assert!(m.inactive("1.2.0", Some(&pack)).is_none());
        pack.name = "other".into();
        assert!(m.inactive("1.2.0", Some(&pack)).is_some());
        assert!(m.takes(Hook::Turn) && m.takes(Hook::History) && m.takes(Hook::MessageDelta));
        assert_eq!(m.extension.as_deref(), Some("voice"));
        for bad in ["packs = []", "paks = ['toy']", "extension = '../x'"] {
            assert!(Manifest::parse(&format!("{bad}\n{live}"), "dice").is_err());
        }
        let misplaced = live.replace("[[tools]]", "[[tools]]\npacks = ['x']");
        assert!(Manifest::parse(&misplaced, "dice").is_err());
    }

    #[test]
    fn program_stays_inside() {
        let dir = Path::new("/p/dice");
        let mut m = Manifest::parse(GOOD, "dice").unwrap();
        assert_eq!(m.program(dir).unwrap(), PathBuf::from("python3"));
        m.command = vec!["./run.sh".into()];
        assert_eq!(m.program(dir).unwrap(), dir.join("./run.sh"));
        m.command = vec!["../x".into()];
        assert!(m.program(dir).is_err());
        m.command = vec!["/bin/x".into()];
        assert!(m.program(dir).is_err());
        // On Windows a leading separator is the root of the current drive.
        #[cfg(windows)]
        {
            m.command = vec![r"\Windows\x.exe".into()];
            assert!(m.program(dir).is_err());
        }
    }
}
