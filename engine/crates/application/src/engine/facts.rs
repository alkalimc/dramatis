//! The facts drawer.

use std::collections::HashMap;

use world::fact;

use super::Engine;
use api::error::{ApiError, ApiResult};
use api::events::WorldChange;
use api::types::*;
use api::views::*;
use projection::convert::{self, world_err};

impl Engine {
    fn fact_view(
        &self,
        conn: &world::Connection,
        audiences: &mut HashMap<world::ChannelId, Vec<PersonRef>>,
        f: &fact::Fact,
        offset: i32,
    ) -> ApiResult<FactView> {
        let audience = match &f.audience {
            fact::Audience::World => Audience::World,
            fact::Audience::Participants(ch) => {
                let persons = match audiences.entry(*ch) {
                    std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        let people = fact::audience_persons(conn, &f.audience)
                            .map_err(world_err)?
                            .unwrap_or_default();
                        e.insert(people.iter().map(|p| self.person_ref(p.as_str())).collect())
                    }
                };
                Audience::Participants {
                    channel: convert::channel_id(*ch),
                    persons: persons.clone(),
                }
            }
            fact::Audience::Own(p) => Audience::Own {
                person: self.person_ref(p.as_str()),
            },
        };
        Ok(FactView {
            id: convert::fact_id(f.id),
            author: convert::author(&f.author),
            audience,
            kind: convert::fact_kind(f.kind),
            subject: f.subject.as_ref().map(|a| match a {
                fact::Subject::Person(p) => Subject::Person {
                    id: convert::person_id(p),
                },
                fact::Subject::User => Subject::User,
            }),
            owner: f.owner.map(convert::fact_owner),
            due: f.due.map(|ms| convert::ts(ms, offset)),
            delivered: f.delivered,
            outcome: f.outcome.map(convert::fact_outcome),
            text: f.text.clone(),
            retracted: f.retracted,
            created_at: convert::ts(f.created_at, offset),
        })
    }

    pub(crate) fn facts_impl(&self, filter: FactFilter) -> ApiResult<FactList> {
        let offset = self.now().offset_min;
        let person = filter.person.as_ref().map(convert::world_person);
        let w = self.w();
        let (live, deleted) = fact::counts(&w).map_err(world_err)?;
        let mut audiences = HashMap::new();
        let listed = fact::list(&w, convert::fact_scope(filter.scope), person.as_ref())
            .map_err(world_err)?;
        let mut items = Vec::with_capacity(listed.len());
        for f in &listed {
            items.push(self.fact_view(&w, &mut audiences, f, offset)?);
        }
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        Ok(FactList {
            total: count(live),
            deleted: count(deleted),
            items,
        })
    }

    pub(crate) fn edit_fact_impl(&self, id: &FactId, text: &str) -> ApiResult<FactId> {
        let text = text.trim();
        if text.is_empty() {
            return Err(ApiError::Invalid {
                field: "text".into(),
            });
        }
        let new = fact::edit(&self.w(), convert::world_fact(id)?, text, self.now().ms)
            .map_err(world_err)?;
        let new = convert::fact_id(new);
        self.changed(vec![
            WorldChange::Fact { id: id.clone() },
            WorldChange::Fact { id: new.clone() },
        ]);
        Ok(new)
    }

    pub(crate) fn retract_impl(&self, id: &FactId, delete: bool) -> ApiResult<()> {
        let f = convert::world_fact(id)?;
        let w = self.w();
        if delete {
            fact::retract(&w, f)
        } else {
            fact::restore(&w, f)
        }
        .map_err(world_err)?;
        drop(w);
        self.changed(vec![WorldChange::Fact { id: id.clone() }]);
        Ok(())
    }

    pub(crate) fn settle_plan_impl(&self, id: &FactId, mark: PlanMark) -> ApiResult<()> {
        let f = convert::world_fact(id)?;
        let w = self.w();
        let plan = fact::get(&w, f).map_err(world_err)?;
        if plan.kind != world::FactKind::Plan {
            return Err(ApiError::Invalid {
                field: "fact".into(),
            });
        }
        let outcome = match mark {
            PlanMark::Done => world::Outcome::Done,
            PlanMark::Dropped => world::Outcome::Dropped,
        };
        let trust = &self.params.world.trust;
        fact::mark(&w, f, outcome, trust).map_err(world_err)?;
        drop(w);
        let mut changes = vec![WorldChange::Fact { id: id.clone() }];
        if mark == PlanMark::Done {
            changes.push(WorldChange::Digest);
        }
        self.changed(changes);
        Ok(())
    }
}
