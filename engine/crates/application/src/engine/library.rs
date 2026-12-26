//! The corpus as a library: search, passages and citation resolution. Every corpus text
//! passes through the user-name substitution on its way out.

use super::Engine;
use crate::corpus::{self, Corpus};
use crate::display::Namer;
use api::error::{ApiError, ApiResult};
use api::types::*;
use api::views::*;
use projection::convert;

/// Hits the library asks the index for; the screen shows them a page at a time.
const SEARCH_WINDOW: usize = 90;

fn nonempty(s: String) -> Option<String> {
    (!s.is_empty()).then_some(s)
}

impl Engine {
    /// Check the file as a corpus, remember it for the next start and ask the front end to
    /// open the home again on it.
    pub(crate) fn set_corpus_impl(&self, path: &str) -> ApiResult<()> {
        let path = corpus::choose(path)?;
        self.home.set_chosen_corpus(&path).map_err(super::io)?;
        (self.ports.restart)();
        Ok(())
    }

    /// Hand a web address to the system browser. Only plain http(s) addresses go out: a
    /// webview opens nothing on its own, and the opener must never be given a path, an
    /// option or another scheme.
    pub(crate) fn open_external_impl(&self, url: &str) -> ApiResult<()> {
        let url = url.trim();
        let web = url.starts_with("https://") || url.starts_with("http://");
        if !web || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(ApiError::Invalid {
                field: "url".into(),
            });
        }
        let open = self
            .ports
            .open_url
            .clone()
            .ok_or(ApiError::NotImplemented)?;
        open(url);
        Ok(())
    }

    fn passage(&self, c: &Corpus, namer: &Namer, u: &folio::Unit) -> Passage {
        Passage {
            citation: convert::unit_citation(u),
            template: u.template.clone(),
            header: namer.show(&u.header),
            text: namer.show(&u.text),
            persons: u.persons.iter().map(|p| self.person_ref(p)).collect(),
            source_url: nonempty(c.manifest.source_url(&u.page)),
        }
    }

    pub(crate) fn search_impl(
        &self,
        query: &str,
        persons: &[PersonId],
        templates: &[String],
    ) -> ApiResult<SearchResults> {
        let c = self.corpus()?;
        if query.trim().is_empty() {
            return Ok(SearchResults {
                hits: Vec::new(),
                confidence: Confidence::Low,
                understood_as: None,
            });
        }
        let namer = self.namer()?;
        let mut request = index::SearchRequest::new(query);
        request.top_k = SEARCH_WINDOW;
        request.filters.persons = persons.iter().map(|p| p.0.clone()).collect();
        request.filters.templates = templates.to_vec();
        let found = c.with_index(|ix| ix.search(&request))?;
        Ok(SearchResults {
            hits: found
                .hits
                .iter()
                .filter_map(|h| h.item.unit())
                .map(|u| self.passage(c, &namer, u))
                .collect(),
            confidence: convert::confidence(found.confidence.level),
            understood_as: found.resolved.map(|r| namer.show(&r.target)),
        })
    }

    pub(crate) fn read_unit_impl(&self, id: &str, around: u32) -> ApiResult<UnitView> {
        let c = self.corpus()?;
        let namer = self.namer()?;
        let found = c.with_index(|ix| ix.get(id, i64::from(around)))?;
        let Some((unit, near)) = found else {
            return Err(ApiError::NotFound);
        };
        // Neighbours come in source order; the ones that start before the unit precede it.
        let at = unit.span_from.unwrap_or(0);
        let (mut before, mut after) = (Vec::new(), Vec::new());
        for n in &near {
            let p = self.passage(c, &namer, n);
            if n.span_from.unwrap_or(0) < at {
                before.push(p);
            } else {
                after.push(p);
            }
        }
        Ok(UnitView {
            unit: self.passage(c, &namer, &unit),
            before,
            after,
        })
    }

    pub(crate) fn templates_impl(&self) -> ApiResult<Vec<String>> {
        let c = self.corpus()?;
        c.with_folio(folio::Folio::templates)
    }

    /// Three levels: the chunk id still exists; else the unit of the same page whose span
    /// overlaps the cited one most; else only the stored links remain.
    pub(crate) fn resolve_impl(&self, cite: &Citation) -> ApiResult<CitationView> {
        let c = self.corpus()?;
        let namer = self.namer()?;
        let source_url = nonempty(c.manifest.source_url(&cite.page));
        let revision_url = nonempty(c.revision_url(&cite.page, cite.revid));
        let view = |status, unit: Option<folio::Unit>| CitationView {
            status,
            passage: unit.map(|u| self.passage(c, &namer, &u)),
            source_url: source_url.clone(),
            revision_url: revision_url.clone(),
        };

        if let Some(u) = c.with_folio(|f| f.unit_by_id(&cite.chunk_id))? {
            return Ok(view(CitationStatus::Current, Some(u)));
        }
        let (from, to) = (i64::from(cite.span_from), i64::from(cite.span_to));
        let best = c.with_folio(|f| f.overlapping_unit(&cite.page, from, to))?;
        Ok(match best {
            Some(u) => view(CitationStatus::Updated, Some(u)),
            None => view(CitationStatus::Gone, None),
        })
    }
}
