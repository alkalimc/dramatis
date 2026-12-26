//! Endpoint access: which model a role points at, where its key comes from, and the
//! [`llm::Endpoint`] a call goes to.

use api::endpoints::{Endpoints, Model, Profile};
pub use model::{Keys, StaticKeys, endpoint, protocol};
use world::quota::Prices;

use crate::error::{Error, Result};

/// A runtime role (chat or host), resolved: profile, model and what is known about the model.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatRole {
    pub profile: Profile,
    pub model: Model,
    pub reasoning: Option<String>,
}

impl ChatRole {
    /// The chat role of an endpoints file. A model the profile does not list is known
    /// only by name: no forced tool, no window, default prices.
    pub fn resolve(endpoints: &Endpoints) -> Result<Self> {
        Self::from_role(endpoints, &Self::roles(endpoints)?.chat)
    }

    /// The host role; the chat role where the file has none.
    pub fn resolve_host(endpoints: &Endpoints) -> Result<Self> {
        let roles = Self::roles(endpoints)?;
        Self::from_role(endpoints, roles.host.as_ref().unwrap_or(&roles.chat))
    }

    fn roles(endpoints: &Endpoints) -> Result<&api::endpoints::Roles> {
        endpoints.roles.as_ref().ok_or(Error::NoEndpoint)
    }

    fn from_role(endpoints: &Endpoints, role: &api::endpoints::Role) -> Result<Self> {
        let profile = endpoints
            .profile(&role.profile)
            .ok_or(Error::NoEndpoint)?
            .clone();
        let model = profile
            .models
            .iter()
            .find(|m| m.id == role.model)
            .cloned()
            .unwrap_or_else(|| Model {
                id: role.model.clone(),
                ..Model::default()
            });
        Ok(Self {
            profile,
            model,
            reasoning: role.reasoning.clone(),
        })
    }

    pub fn forced_tool(&self) -> bool {
        self.model.forced_tool == Some(true)
    }

    /// Request a JSON document when choosing a single tool is unavailable.
    pub(crate) fn structured_wrapup(&self) -> bool {
        self.model.emulated_tools()
            || (self.profile.wire_api.may_force_tool() && !self.forced_tool())
    }

    /// Whether this role's model is billed per call rather than per token.
    pub fn per_request(&self) -> bool {
        self.model.per_request()
    }

    pub fn prices(&self) -> Option<Prices> {
        match (
            self.model.price_in,
            self.model.price_in_cached,
            self.model.price_out,
        ) {
            (Some(input), Some(cached_input), Some(output)) => Some(Prices {
                input,
                cached_input,
                output,
            }),
            _ => None,
        }
    }

    /// Price of writing a cache entry relative to the plain input price, where both
    /// are configured.
    pub fn cache_write_ratio(&self) -> Option<f64> {
        match (self.model.price_in, self.model.price_in_cache_write) {
            (Some(input), Some(write)) if input > 0.0 && write >= 0.0 => Some(write / input),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_resolve_pricing_and_unlisted_models() {
        let e = Endpoints::from_toml(
            "[[profile]]\nname='p'\nbase_url='http://127.0.0.1:1/v1'\nwire_api='messages'\n\
             [[profile.model]]\nid='m'\nforced_tool=true\ncontext_window=1000\ncache_min_prefix=512\n\
             cache_breakpoints=2\nprice_in=1.0\nprice_in_cached=0.1\nprice_in_cache_write=1.5\nprice_out=4.0\n\
             [roles]\nchat={profile='p', model='m'}\n",
        )
        .unwrap();
        let r = ChatRole::resolve(&e).unwrap();
        assert!(r.forced_tool());
        assert_eq!(r.prices().unwrap().cached_input, 0.1);
        assert_eq!(r.cache_write_ratio(), Some(1.5));
        let unlisted = Endpoints::from_toml(
            "[[profile]]\nname='p'\nbase_url='x'\nwire_api='chat'\n[roles]\nchat={profile='p', model='typed'}\n",
        )
        .unwrap();
        let r = ChatRole::resolve(&unlisted).unwrap();
        assert!(!r.forced_tool());
        assert_eq!(r.model.id, "typed");
        assert_eq!(r.cache_write_ratio(), None);
        assert!(matches!(
            ChatRole::resolve(&Endpoints::default()),
            Err(Error::NoEndpoint)
        ));
        let with_host = Endpoints::from_toml(
            "[[profile]]\nname='p'\nbase_url='x'\nwire_api='chat'\n[roles]\n\
             chat={profile='p', model='c'}\nhost={profile='p', model='h', reasoning='low'}\n",
        )
        .unwrap();
        let h = ChatRole::resolve_host(&with_host).unwrap();
        assert_eq!(
            (h.model.id.as_str(), h.reasoning.as_deref()),
            ("h", Some("low"))
        );
        assert_eq!(ChatRole::resolve(&with_host).unwrap().model.id, "c");
        assert_eq!(ChatRole::resolve_host(&unlisted).unwrap().model.id, "typed");
    }
}
