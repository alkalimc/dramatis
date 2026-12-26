/// A dependency mismatch. Consumers can localize by code without parsing diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inactive {
    pub code: InactiveCode,
    pub subject: String,
    pub required: String,
    pub actual: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InactiveCode {
    App,
    NoPack,
    Pack,
    PackVersion,
    Extension,
    Capability,
}

/// One folder of the plugins folder, as the settings list shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Listing {
    /// The folder's name.
    pub name: String,
    pub version: String,
    pub description: String,
    pub hooks: Vec<String>,
    /// The tools the plugin adds, by the name the model sees.
    pub tools: Vec<String>,
    /// The stored preference, including when temporarily inactive.
    pub enabled: bool,
    /// An unmet dependency. Re-evaluated for each opened corpus.
    pub inactive: Option<Inactive>,
    pub requested: Vec<String>,
    pub granted: Vec<String>,
    /// Why the manifest is unusable.
    pub problem: Option<String>,
    /// The last failure of the running plugin, or that it was stopped.
    pub status: Option<String>,
}

/// What a failed set-enabled says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unknown(String),
    Invalid(String),
    Io(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Unknown(n) => write!(f, "no plugin `{n}`"),
            Error::Invalid(e) => write!(f, "the manifest is invalid: {e}"),
            Error::Io(e) => f.write_str(e),
        }
    }
}

impl std::error::Error for Error {}

/// The operations available in the settings panel. This interface grants no
/// ability to invoke tools or to observe messages.
pub trait Settings: Send + Sync {
    fn list(&self, pack: Option<&super::PackInfo>) -> Vec<Listing>;
    fn configure(&self, name: &str, on: bool, grants: &[String]) -> Result<(), Error>;
    fn publish(&self, _signal: super::Signal) {}
    /// Only used for reclaiming stale resources. A current instance still
    /// needs an actual approval check before every externally visible effect.
    fn loaded(&self, _plugin: &str, _instance: u64) -> bool {
        true
    }
    fn active_revision(&self, _plugin: &str, _pack: &super::PackInfo) -> Option<u64> {
        None
    }
    fn authorized(&self, plugin: &str, revision: u64, pack: &super::PackInfo) -> bool {
        self.active_revision(plugin, pack) == Some(revision)
    }
}

/// An application opened without a plugin host.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoPlugins;

impl Settings for NoPlugins {
    fn list(&self, _: Option<&super::PackInfo>) -> Vec<Listing> {
        Vec::new()
    }

    fn configure(&self, name: &str, _: bool, _: &[String]) -> Result<(), Error> {
        Err(Error::Unknown(name.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_a_host_every_plugin_is_unknown() {
        let settings: &dyn Settings = &NoPlugins;
        assert!(settings.list(None).is_empty());
        assert_eq!(
            settings.configure("dice", true, &[]),
            Err(Error::Unknown("dice".into()))
        );
    }
}
