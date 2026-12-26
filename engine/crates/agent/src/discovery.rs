//! Local discovery tools share stable passage ids. A search only shows previews.
//! Opening a result is the only tool that marks its body as read.
use crate::{Agent, error::Result, session::Turn, text::Names};
use api::tools::Search;
use api::views::ToolAction;
use index::{Item, Source};
use serde_json::{Value, json};
use std::collections::HashSet;

const SNIPPET: usize = 200;
fn preview(names: &Names, text: &str, terms: &[String]) -> String {
    let text = names.sub(text.trim());
    let start = index::passage_start(&text, terms, SNIPPET);
    let mut chars = text[start..].chars();
    let mut s: String = chars.by_ref().take(SNIPPET).collect();
    if start > 0 {
        s.insert(0, '…');
    }
    if chars.next().is_some() {
        s.push('…');
    }
    s
}

pub(crate) fn result(names: &Names, unit: &folio::Unit, terms: &[String]) -> Value {
    let mut row = metadata(names, unit);
    row["snippet"] = json!(preview(names, &unit.text, terms));
    row
}

fn metadata(names: &Names, unit: &folio::Unit) -> Value {
    let title = if unit.header.trim().is_empty() {
        &unit.title
    } else {
        &unit.header
    };
    json!({
        "id":unit.id,
        "title":names.sub(title),
        "source":names.sub(&unit.page),
        "citation":format!("[#{}]", unit.id)
    })
}

pub(crate) fn opened(
    names: &Names,
    id: &str,
    units: &[folio::Unit],
    seen: &HashSet<String>,
) -> String {
    let rows = units
        .iter()
        .map(|unit| {
            let mut row = metadata(names, unit);
            if seen.contains(&unit.id) {
                row["in_context"] = json!(true);
            } else {
                row["text"] = json!(names.sub(unit.text.trim()));
            }
            row
        })
        .collect::<Vec<_>>();
    json!({"type":"get_chunk","id":id,"results":rows}).to_string()
}

/// Only called on tool results. A user's pasted JSON or an id in a preview
/// must not prevent the underlying passage from being opened.
pub(crate) fn collect_opened(text: &str, seen: &mut HashSet<String>) {
    if !text.starts_with('{') {
        return;
    }
    let Ok(doc) = serde_json::from_str::<Value>(text) else {
        return;
    };
    if doc["type"] != "get_chunk" {
        return;
    }
    if let Some(items) = doc["results"].as_array() {
        for item in items {
            if item["text"].is_string()
                && item["truncated"] != true
                && let Some(id) = item["id"].as_str()
            {
                seen.insert(id.to_owned());
            }
        }
    }
}

impl Agent {
    pub(crate) fn search_results(
        &self,
        turn: &mut Turn,
        mut search: Search,
        names: &Names,
    ) -> Result<String> {
        let query = search.query.trim();
        let limit = search.limit.unwrap_or(4);
        if query.is_empty() || !(1..=8).contains(&limit) {
            return Ok(json!({"type":"search","results":[], "error":"expected nonempty query and limit 1..8"}).to_string());
        }
        self.show_action(
            turn,
            ToolAction::Search {
                query: query.into(),
            },
        )?;
        let off = world::bond::disabled(&self.db())?;
        let mut persons = search.persons.take().unwrap_or_default();
        let filtered = !persons.is_empty();
        persons.retain(|id| !off.iter().any(|p| p.as_str() == id));
        if filtered && persons.is_empty() {
            return Ok(json!({"type":"search","query":query,"results":[]}).to_string());
        }
        // The model may deliberately look up an item it saw earlier. Keep the
        // ranking stable and let get_chunk deduplicate full bodies separately.
        let mut response =
            self.retrieve(turn.channel, &turn.speaker, query, persons, &HashSet::new())?;
        crate::dispatch::drop_disabled(&mut response, &off);
        let level = response.confidence.level;
        turn.level = Some(level);
        let terms = self.ix().segmenter().segment_for_query(query);
        let mut results = Vec::new();
        for hit in response.hits.iter().take(usize::from(limit)) {
            turn.shown.push(hit.item.id().to_owned());
            let mut row = match &hit.item {
                Item::Unit(u) => result(names, u, &terms),
                Item::Memory { id, text } => {
                    json!({"kind":"memory","text":names.sub(text.trim()),"tag":format!("[#{id}]")})
                }
            };
            if let Some(ref source) = hit.source {
                row["relation"] = json!(match source {
                    Source::Own => "about_speaker",
                    Source::Lived => "same_scene",
                    Source::InScope => "familiar",
                    Source::OutOfScope => "reference_only",
                    Source::Memory => "memory",
                });
            }
            results.push(row);
        }
        Ok(json!({"type":"search","query":query,"confidence":level,"results":results}).to_string())
    }
}
