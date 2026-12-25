use super::*;

pub(super) fn inspect(path: &Path) -> Result<()> {
    let folio = Folio::open(path).with_context(|| format!("opening {}", path.display()))?;
    let manifest = folio.manifest();

    println!("corpus     {}", path.display());
    match (manifest.pack.as_str(), manifest.pack_version.as_str()) {
        ("", _) => println!("pack       (unnamed)"),
        (name, "") => println!("pack       {name}"),
        (name, version) => println!("pack       {name} v{version}"),
    }
    println!("format     {}", manifest.format_version);
    println!("parser     v{}", manifest.parser_version);
    match manifest.segmenter.as_str() {
        "" => println!("segmenter  (none declared; bigram)"),
        spec => println!("segmenter  {spec}"),
    }
    println!("units      {}", manifest.unit_count);
    println!("people     {}", folio.person_count()?);
    println!("fingerprint {}", manifest.build_fingerprint);
    println!("revid max  {}", manifest.source_revid_max);
    println!(
        "user name  {:?} (placeholder in stored text)",
        folio.user_placeholder()
    );

    println!("\nrequires");
    if manifest.requires.is_empty() {
        println!("  (nothing)");
    }
    for requirement in &manifest.requires {
        // Reaching this point means the requirement is implemented — `Folio::open` refuses
        // otherwise — so printing it is a statement about the contract, not a check.
        println!("  {requirement}  [implemented]");
    }

    println!("\nunits by template");
    let stats = folio.template_stats()?;
    if stats.is_empty() {
        // The corpus carries no size statistics: count what is there.
        let mut stmt = folio.conn().prepare(
            "SELECT template, COUNT(*) FROM chunks GROUP BY template ORDER BY 2 DESC, 1",
        )?;
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (template, count) = row?;
            println!("  {template:<10} {count:>7}");
        }
    }
    for stats in stats {
        println!(
            "  {:<10} {:>7}  chars p50 {:>4}  p95 {:>4}  max {:>5}",
            stats.template, stats.count, stats.embed_p50, stats.embed_p95, stats.embed_max
        );
    }
    Ok(())
}

fn preview(text: &str, chars: usize) -> String {
    let flat = text.replace('\n', " ");
    let mut out: String = flat.chars().take(chars).collect();
    if flat.chars().count() > chars {
        out.push('…');
    }
    out
}

pub(super) fn search(path: &Path, request: &SearchRequest) -> Result<()> {
    let index = open_index(path)?;
    let segmenter = index.segmenter();
    println!("segmenter  {} (from the corpus manifest)", segmenter.name());
    let all = segmenter.segment(&request.query);
    let queried = segmenter.segment_for_query(&request.query);
    println!("tokens     {all:?}");
    if queried != all {
        // Stopwords are dropped from queries only; the index keeps them. Showing both makes
        // the difference visible rather than something to discover from a score.
        println!("queried    {queried:?}  (stopwords dropped)");
    }
    println!();

    let response = index.search(request)?;
    if let Some(resolved) = &response.resolved {
        let how = match resolved.how {
            index::How::Unique => "alias     ",
            index::How::Qualified => "qualified ",
            index::How::Word => "word      ",
        };
        let person = resolved.person.as_deref().unwrap_or("(not a person)");
        println!(
            "{how} {} → {}  person={person}\n",
            resolved.alias, resolved.target
        );
    }
    if let Some(ambiguity) = &response.ambiguous {
        // Reported rather than resolved: the source says this name means several things.
        println!(
            "ambiguous  {} may refer to {} things: {}",
            ambiguity.alias,
            ambiguity.candidates.len(),
            ambiguity.candidates.join(" · ")
        );
        println!("           the query did not say which; results below are unrestricted\n");
    }

    let manifest = index.folio().manifest();
    for (rank, hit) in response.hits.iter().enumerate() {
        let source = hit
            .source
            .map(|s| format!("{s:?}").to_lowercase())
            .unwrap_or_else(|| "unscoped".into());
        match &hit.item {
            Item::Unit(unit) => {
                println!(
                    "{}. [{}] {}  score={:.3} (bm25 {:.3})  {source}",
                    rank + 1,
                    unit.template,
                    unit.title,
                    hit.score,
                    hit.unweighted
                );
                println!("   {}", unit.header);
                println!("   {}", preview(&unit.text, 110));
                println!(
                    "   {} rev.{}  {}  persons={:?}",
                    unit.page,
                    unit.revid.unwrap_or(0),
                    manifest.source_url(&unit.page),
                    unit.persons
                );
                for neighbour in &hit.neighbours {
                    println!("   ↳ {}", preview(&neighbour.text, 60));
                }
            }
            Item::Memory { id, text } => {
                println!(
                    "{}. [memory {id}] score={:.3}  {}",
                    rank + 1,
                    hit.score,
                    preview(text, 110)
                );
            }
        }
        println!();
    }
    if !response.excluded.is_empty() {
        println!("in session {}", response.excluded.join(" "));
    }

    let c = &response.confidence;
    println!(
        "confidence {:?}  top1={:.3}  entropy={:.3}",
        c.level, c.top1, c.entropy
    );
    let t = &response.trace;
    println!(
        "latency    normalise {}us  lexical {}us ({} candidates)  fetch {}us  scope {}us  \
         expand {}us  total {}us",
        t.normalise_us,
        t.lexical_us,
        t.lexical_candidates,
        t.fetch_us,
        t.scope_us,
        t.expand_us,
        t.total_us()
    );
    Ok(())
}

pub(super) fn people(
    path: &Path,
    topic: &str,
    among: Vec<String>,
    exclude: Vec<String>,
    k: usize,
    all: bool,
    p: &FindPeople,
) -> Result<()> {
    let index = open_index(path)?;
    let scope = (!among.is_empty()).then_some(among.as_slice());
    let found = if k > 0 {
        index.find_people(topic, scope, k, &exclude)?
    } else if all {
        index.ranked(topic, scope, &exclude, p)?
    } else {
        index.recommend(topic, scope, &exclude, p)?
    };
    let kept: Vec<String> = if all && k == 0 {
        found
            .clone()
            .most_relevant(p)
            .persons
            .into_iter()
            .map(|m| m.person)
            .collect()
    } else {
        Vec::new()
    };
    for (rank, person) in found.persons.iter().enumerate() {
        let mark = if kept.contains(&person.person) {
            "*"
        } else {
            " "
        };
        println!(
            "{}.{} {}  bm25={:.3}  fit={:.3}  {:?}  matched {}  specific {}  attributed {}",
            rank + 1,
            mark,
            person.person,
            person.score,
            person.fit,
            person.level,
            person.matched,
            person.specific,
            person.attributed
        );
        println!(
            "   [{}] {}",
            person.reason.template,
            preview(&person.reason.text, 100)
        );
    }
    let c = &found.confidence;
    println!(
        "\nconfidence {:?}  top1={:.3}  entropy={:.3}",
        c.level, c.top1, c.entropy
    );
    Ok(())
}
