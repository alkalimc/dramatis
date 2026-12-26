//! Who may have a session at all: a person with a `system` persona prompt in the corpus, or the
//! host with its in-world layer. Everyone else is treated like a disabled person: never
//! addressed, asked, pulled in, offered or opened with.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use folio::{Folio, Result};

/// The subject the host's prompts are stored under.
pub const HOST: &str = "host";

type Overrides = HashMap<String, BTreeMap<String, String>>;

/// Shared by roster, chat and guest turns. Large persona bodies stay in the
/// pinned folio until a turn actually needs them.
pub struct Personas {
    persons: BTreeSet<String>,
    layers: HostLayers,
    overrides: Overrides,
}

impl Personas {
    pub fn load(folio: &Folio) -> Result<Self> {
        Self::with_overrides(folio, Overrides::new())
    }

    /// A blank local system slot removes the persona for this selection.
    pub fn with_overrides(folio: &Folio, overrides: Overrides) -> Result<Self> {
        let mut persons: BTreeSet<_> = folio
            .prompt_slots()?
            .into_iter()
            .filter_map(|(subject, slot)| (slot == "system" && subject != HOST).then_some(subject))
            .collect();
        for (subject, slots) in &overrides {
            if subject != HOST
                && let Some(body) = slots.get("system")
            {
                if body.trim().is_empty() {
                    persons.remove(subject);
                } else {
                    persons.insert(subject.clone());
                }
            }
        }
        let host = |name| slot(folio, &overrides, HOST, name).map(Option::unwrap_or_default);
        let layers = HostLayers {
            in_world: host("in_world")?,
            meta: host("meta")?,
        };
        Ok(Self {
            persons,
            layers,
            overrides,
        })
    }

    /// Whether this person may be given a session.
    pub fn has_persona(&self, person: &str) -> bool {
        self.persons.contains(person)
    }

    pub fn layers(&self) -> &HostLayers {
        &self.layers
    }

    /// Every person who may have a session, by id.
    pub fn persons(&self) -> impl Iterator<Item = &str> {
        self.persons.iter().map(String::as_str)
    }

    /// `persons` without those who have no persona, order kept.
    pub fn filter(&self, persons: Vec<world::PersonId>) -> Vec<world::PersonId> {
        persons
            .into_iter()
            .filter(|p| self.has_persona(p.as_str()))
            .collect()
    }
}

/// One person's persona text as the corpus stores it (placeholders not yet replaced).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Persona {
    pub system: String,
    /// Habits of speech; empty when the corpus has none.
    pub tone: String,
    /// The person's own lines, one per line; empty when the corpus has none.
    pub lines: String,
}

fn slot(folio: &Folio, overrides: &Overrides, subject: &str, name: &str) -> Result<Option<String>> {
    if let Some(body) = overrides.get(subject).and_then(|s| s.get(name)) {
        return Ok(Some(body.clone()));
    }
    folio.prompt(subject, name)
}

impl Personas {
    pub fn system(&self, folio: &Folio, person: &str) -> Result<Option<String>> {
        if !self.has_persona(person) {
            return Ok(None);
        }
        Ok(slot(folio, &self.overrides, person, "system")?.filter(|b| !b.trim().is_empty()))
    }

    pub fn person(&self, folio: &Folio, person: &str) -> Result<Option<Persona>> {
        let Some(system) = self.system(folio, person)? else {
            return Ok(None);
        };
        let get = |name| slot(folio, &self.overrides, person, name).map(Option::unwrap_or_default);
        Ok(Some(Persona {
            system,
            tone: get("tone")?,
            lines: get("lines")?,
        }))
    }
}

/// The host's two layers. `meta` is only ever read into the host's own session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostLayers {
    pub in_world: String,
    pub meta: String,
}
