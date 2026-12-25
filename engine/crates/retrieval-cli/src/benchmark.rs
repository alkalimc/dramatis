use super::*;

/// How many queries to draw from the corpus when neither queries nor a suite are given.
const SAMPLED_QUERIES: usize = 8;

/// Draw bench queries from the corpus itself.
///
/// A list of terms written into this file cannot live here: naming things worth searching
/// for means naming the subject matter, and this repository holds mechanism only. One title
/// per template, then more from the head of the corpus. Deterministic, so two runs on one
/// corpus are comparable.
fn sampled_queries(folio: &Folio, want: usize) -> Result<Vec<String>> {
    const USABLE: &str = "title IS NOT NULL AND length(title) BETWEEN 4 AND 24";
    let mut out: Vec<String> = Vec::new();
    for sql in [
        format!("SELECT title FROM chunks WHERE {USABLE} GROUP BY template ORDER BY MIN(ord)"),
        format!("SELECT title FROM chunks WHERE {USABLE} ORDER BY ord"),
    ] {
        let mut stmt = folio.conn().prepare(&sql)?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        for row in rows {
            if out.len() >= want {
                return Ok(out);
            }
            let title = row?;
            if !out.contains(&title) {
                out.push(title);
            }
        }
    }
    Ok(out)
}

/// Latency percentiles in microseconds, nearest rank.
struct Percentiles {
    p50: u128,
    p95: u128,
    p99: u128,
    max: u128,
}

impl Percentiles {
    fn of(samples: &mut [u128]) -> Self {
        samples.sort_unstable();
        let at = |q: f64| samples[((samples.len() - 1) as f64 * q).round() as usize];
        Self {
            p50: at(0.50),
            p95: at(0.95),
            p99: at(0.99),
            max: samples[samples.len() - 1],
        }
    }
}

fn ms(us: u128) -> f64 {
    us as f64 / 1000.0
}

pub(super) fn bench(
    path: &Path,
    queries: Vec<String>,
    suite: Option<&Path>,
    suite_queries: usize,
    iterations: usize,
    output: Output<'_>,
) -> Result<()> {
    let Output {
        name,
        markdown: report,
        json: json_out,
    } = output;
    // Queries are read before the corpus is opened, and only their text is kept, so the
    // peak below is the retriever's rather than the suite parser's.
    let queries = match (queries.is_empty(), suite) {
        (false, _) => queries,
        (true, Some(suite)) => eval::suite::stratified_texts(suite, suite_queries)
            .with_context(|| format!("reading {}", suite.display()))?,
        (true, None) => Vec::new(),
    };
    let before = mem::resident_bytes();
    let started = Instant::now();
    let index = open_index(path)?;
    let open_ms = started.elapsed().as_secs_f64() * 1000.0;
    let after_open = mem::resident_bytes();
    let queries = if queries.is_empty() {
        sampled_queries(index.folio(), SAMPLED_QUERIES)?
    } else {
        queries
    };
    if queries.is_empty() {
        anyhow::bail!("no queries: pass --query or --suite, or use a corpus with titled units");
    }
    // The person with the most own units: the heaviest knowledge-scope lookup there is.
    let person: Option<String> = index
        .folio()
        .conn()
        .query_row(
            "SELECT person_id FROM unit_persons GROUP BY person_id \
             ORDER BY COUNT(*) DESC, person_id LIMIT 1",
            [],
            |row| row.get(0),
        )
        .ok();

    let params = index.params().clone();
    println!(
        "corpus     {} units  (open {open_ms:.0} ms)",
        index.folio().manifest().unit_count
    );
    println!(
        "queries    {}  iterations {iterations}  top_k {}  candidates {}  neighbours {}\n",
        queries.len(),
        params.top_k,
        params.candidates,
        params.neighbours
    );

    let request = |query: &str, as_person: Option<&String>| SearchRequest {
        as_person: as_person.cloned(),
        ..SearchRequest::new(query)
    };
    // One warm pass: a cold first query pays for the page cache and statement preparation,
    // which no user pays twice.
    for query in &queries {
        index.search(&request(query, None))?;
        index.search(&request(query, person.as_ref()))?;
    }

    let mut lexical_stage = Vec::with_capacity(iterations * queries.len());
    let mut unscoped = Vec::with_capacity(lexical_stage.capacity());
    let mut scoped = Vec::with_capacity(lexical_stage.capacity());
    let wall = Instant::now();
    for _ in 0..iterations {
        for query in &queries {
            let started = Instant::now();
            let response = index.search(&request(query, None))?;
            unscoped.push(started.elapsed().as_micros());
            lexical_stage.push(response.trace.lexical_us);
        }
    }
    let wall = wall.elapsed();
    let searches = unscoped.len();
    if person.is_some() {
        for _ in 0..iterations {
            for query in &queries {
                let started = Instant::now();
                index.search(&request(query, person.as_ref()))?;
                scoped.push(started.elapsed().as_micros());
            }
        }
    }
    let peak = mem::peak_resident_bytes();
    let throughput = searches as f64 / wall.as_secs_f64();

    let lexical = Percentiles::of(&mut unscoped);
    let stage = Percentiles::of(&mut lexical_stage);
    let scoped = (!scoped.is_empty()).then(|| Percentiles::of(&mut scoped));
    let line = |label: &str, p: &Percentiles| {
        format!(
            "| {label} | {:.2} | {:.2} | {:.2} | {:.2} |",
            ms(p.p50),
            ms(p.p95),
            ms(p.p99),
            ms(p.max)
        )
    };

    let mut out = String::new();
    let _ = writeln!(out, "# Bench\n");
    let _ = writeln!(
        out,
        "Generated by `{name} bench --report`. Do not edit.\n\n\
         - corpus: `{}` · {} units · fingerprint `{}`\n\
         - {} queries × {iterations} iterations; `retrieve.top_k` {} · `retrieve.candidates` {} \
         · neighbours {} per side; warm (one untimed pass first)\n\
         - build: {} · {}\n",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default(),
        index.folio().manifest().unit_count,
        index.folio().manifest().build_fingerprint,
        queries.len(),
        params.top_k,
        params.candidates,
        params.neighbours,
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        std::env::consts::ARCH,
    );
    let _ = writeln!(out, "| Key | Value |\n| --- | ---: |");
    let _ = writeln!(out, "| `bench.lexical.p50` | {:.2} ms |", ms(lexical.p50));
    let _ = writeln!(out, "| `bench.lexical.p95` | {:.2} ms |", ms(lexical.p95));
    let _ = writeln!(
        out,
        "| `bench.resident_peak` | {:.1} MB |",
        peak as f64 / 1e6
    );
    let _ = writeln!(out, "| `bench.throughput` | {throughput:.0} searches/s |");
    let _ = writeln!(
        out,
        "\n`bench.lexical.*` is one whole `search` call on the maintainer surface: alias stage, \
         FTS5, unit fetch and neighbour expansion.\n"
    );
    let _ = writeln!(
        out,
        "| Latency (ms) | p50 | p95 | p99 | max |\n| --- | ---: | ---: | ---: | ---: |"
    );
    let _ = writeln!(out, "{}", line("search, no person", &lexical));
    let _ = writeln!(out, "{}", line("FTS5 stage alone", &stage));
    if let Some(scoped) = &scoped {
        let _ = writeln!(
            out,
            "{}",
            line("search, as the person with most units", scoped)
        );
    }
    let _ = writeln!(
        out,
        "\n| Resident memory | MB |\n| --- | ---: |\n\
         | before opening | {:.1} |\n| corpus open, segmenter loaded | {:.1} |\n\
         | after the runs | {:.1} |\n| peak | {:.1} |",
        before as f64 / 1e6,
        after_open as f64 / 1e6,
        mem::resident_bytes() as f64 / 1e6,
        peak as f64 / 1e6
    );
    let _ = writeln!(
        out,
        "\nThe retrieval layer alone, in this process; the SQLite page cache is part of it."
    );
    print!("{out}");
    if let Some(report) = report {
        std::fs::write(report, &out).with_context(|| format!("writing {}", report.display()))?;
        println!("\nwrote {}", report.display());
    }
    if let Some(out) = json_out {
        let payload = serde_json::json!({
            "folio_fingerprint": index.folio().manifest().build_fingerprint,
            "keys": {
                "bench.lexical.p50": ms(lexical.p50),
                "bench.lexical.p95": ms(lexical.p95),
                "bench.resident_peak": peak as f64 / 1e6,
                "bench.throughput": throughput,
            },
        });
        std::fs::write(out, serde_json::to_string_pretty(&payload)? + "\n")
            .with_context(|| format!("writing {}", out.display()))?;
        println!("wrote {}", out.display());
    }
    Ok(())
}
