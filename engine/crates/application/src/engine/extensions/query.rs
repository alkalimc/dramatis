use super::*;

impl Engine {
    pub(super) fn public_query(
        &self,
        call: &Invocation,
        method: &str,
        args: &Value,
    ) -> ExchangeResult {
        let c = self.corpus().map_err(|_| "unavailable")?;
        let pack = &c.plugin_pack;
        let person = |p: &crate::corpus::Person| json!({"id":p.id,"name":p.display});
        match method {
            "corpus.get_info" => {
                Ok(json!({"name":pack.name,"version":pack.version,"extensions":pack.extensions}))
            }
            "people.list" => Ok(json!(
                c.persons()
                    .iter()
                    .skip(args["offset"].as_u64().unwrap_or(0) as usize)
                    .take(50)
                    .map(person)
                    .collect::<Vec<_>>()
            )),
            "people.get" => {
                let id = field(args, "id", 128)?;
                c.persons()
                    .iter()
                    .find(|p| p.id == id)
                    .map(person)
                    .ok_or("missing")
            }
            "corpus.catalog" => {
                let ns = field(args, "namespace", 64)?;
                if !call.principal.allows(&format!("extension:{ns}")) {
                    return Err("permission");
                }
                let selected = args
                    .get("person")
                    .map(|_| field(args, "person", 128))
                    .transpose()?;
                let data = c
                    .with_folio(|f| f.extensions())
                    .map_err(|_| "unavailable")?;
                let e = data.get(ns).ok_or("missing")?;
                let person = selected.and_then(|id| e.persons.get(id));
                Ok(json!({"version":e.version.get(),"defaults":e.defaults,"person":person}))
            }
            "corpus.search" => {
                let mut req = index::SearchRequest::new(field(args, "query", 256)?);
                req.top_k = 5;
                let hits = c
                    .with_index(|i| i.search(&req))
                    .map_err(|_| "unavailable")?;
                Ok(json!(
                    hits.hits
                        .iter()
                        .filter_map(|h| h.item.unit())
                        .take(5)
                        .map(|u| json!({
                            "id":u.id,"text":plugin_api::clip(&u.text,512),"page":u.page
                        }))
                        .collect::<Vec<_>>()
                ))
            }
            _ => Err("unsupported"),
        }
    }

    pub(super) fn save_query(
        &self,
        call: &Invocation,
        method: &str,
        args: &Value,
    ) -> ExchangeResult {
        if method == "world.get_time" {
            return Ok(json!({"ms":self.now().ms}));
        }
        let id = source(call)?;
        let w = self.w();
        let ch = channel::get(&w, id).map_err(|_| "no_channel")?;
        match method {
            "channel.get" => Ok(
                json!({"id":id.to_string(),"name":ch.name,"topic":ch.topic,"kind":ch.kind.as_str()}),
            ),
            "channel.members" => Ok(json!(
                ch.participants
                    .iter()
                    .map(convert::author)
                    .collect::<Vec<_>>()
            )),
            "messages.recent" | "messages.search" => {
                let limit = args["limit"].as_u64().unwrap_or(10).clamp(1, 20) as usize;
                let term = if method == "messages.search" {
                    field(args, "query", 256)?.to_lowercase()
                } else {
                    String::new()
                };
                let rows = message::history(
                    &w,
                    id,
                    None,
                    if term.is_empty() { limit as u32 } else { 100 },
                )
                .map_err(|_| "unavailable")?;
                let mut found=rows.iter().rev().filter(|m|!m.text.is_empty() && (term.is_empty()||m.text.to_lowercase().contains(&term)))
                    .take(limit).map(|m|json!({"id":m.id.to_string(),"author":convert::author(&m.author),"at":m.at,
                        "text":plugin_api::clip(&m.text,512),"truncated":m.text.chars().nth(512).is_some()})).collect::<Vec<_>>();
                found.reverse();
                Ok(json!(found))
            }
            _ => Err("unsupported"),
        }
    }
}
