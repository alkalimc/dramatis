//! Agent-specific lookups. The application shares message and quota projections.

use api::types as t;
use folio::Folio;
use world::{ChannelId, PersonId};

use crate::error::Result;
pub use projection::convert::{
    author, call_shape, channel_id, citation, confidence, fact_id, message, message_id, mode,
    person_id, quota_status, stored_citation as unit_citation, tier, world_mode,
};

/// A person with the corpus's display name (the id when the roster lacks him).
pub fn person_ref(folio: &Folio, p: &str) -> Result<t::PersonRef> {
    let name = folio
        .person(p)?
        .map(|x| x.display)
        .unwrap_or_else(|| p.to_owned());
    let pronoun = t::Pronoun::of(&folio.manifest().wording, &folio.facets(p)?);
    Ok(t::PersonRef {
        id: t::PersonId(p.to_owned()),
        name,
        pronoun,
    })
}

pub fn target_person(p: &PersonId) -> t::Target {
    t::Target::Person { id: person_id(p) }
}

pub fn target_channel(c: ChannelId) -> t::Target {
    t::Target::Channel { id: channel_id(c) }
}
