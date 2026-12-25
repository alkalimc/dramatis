//! Host-independent command line for retrieval and measurement.
mod benchmark;
mod evaluation;
mod mem;
mod search;

use benchmark::bench;
use evaluation::{Fit, calibrate, evaluate};
use search::{inspect, people, search};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};
use clap::Subcommand;
use folio::Folio;
use index::params::{FindPeople, Retrieve};
use index::{Filters, Index, Item, Normalise, RerankPolicy, SearchMode, SearchRequest};

pub struct Host {
    pub name: &'static str,
    pub folio_env: &'static str,
    pub suite_env: &'static str,
}

struct Output<'a> {
    name: &'static str,
    json: Option<&'a Path>,
    markdown: Option<&'a Path>,
}

#[derive(Subcommand)]
pub enum Command {
    /// What this corpus contains, and what it requires of a reader.
    Inspect,
    /// Search, and show what came back with its confidence and trace.
    Search {
        query: String,
        /// Window size; 0 means `retrieve.top_k`.
        #[arg(long, default_value_t = 0)]
        top_k: usize,
        /// Rank for this person: tag each hit by where it sits in their knowledge.
        #[arg(long)]
        as_person: Option<String>,
        #[arg(long)]
        template: Vec<String>,
        #[arg(long)]
        person: Vec<String>,
        #[arg(long)]
        page: Vec<String>,
        /// Units already in the session.
        #[arg(long)]
        exclude: Vec<String>,
        /// auto | lexical | hybrid | dense.
        #[arg(long, default_value = "auto")]
        mode: String,
    },
    /// People whose own units match a topic.
    People {
        topic: String,
        /// Restrict to these people (a group's participants).
        #[arg(long)]
        among: Vec<String>,
        /// Never offer these people.
        #[arg(long)]
        exclude: Vec<String>,
        /// Rank by raw best-unit score and show that many people, with no cut. 0 means
        /// the recommendation: the crowd discount and the cut to the natural cluster.
        #[arg(long, default_value_t = 0)]
        k: usize,
        /// Show the discounted list before the cut, marking who is kept.
        #[arg(long)]
        all: bool,
        /// Override `find_people.crowd` · `solo` · `window` · `gap` · `plateau`, for tuning.
        #[arg(long)]
        crowd: Option<f64>,
        #[arg(long)]
        solo: Option<usize>,
        #[arg(long)]
        window: Option<usize>,
        #[arg(long)]
        gap: Option<f64>,
        #[arg(long)]
        plateau: Option<usize>,
    },
    /// Score retrieval against the structural benchmark.
    ///
    /// With `--compare-alias` the three alias settings run over identical queries and each
    /// is compared with the one before it by a paired bootstrap.
    Evaluate {
        /// The suite, as JSONL. Defaults to the suite environment variable of the host.
        #[arg(long)]
        suite: Option<PathBuf>,
        /// Cut-off for every metric (the window retrieved is this wide).
        #[arg(long, default_value_t = 10)]
        k: usize,
        /// Score a stratified subsample. 0 means the whole suite.
        #[arg(long, default_value_t = 0)]
        sample: usize,
        /// Run all three alias settings and compare them pairwise.
        #[arg(long)]
        compare_alias: bool,
        /// Write the machine-readable report here.
        #[arg(long)]
        json: Option<PathBuf>,
        /// Write the markdown report here.
        #[arg(long)]
        markdown: Option<PathBuf>,
    },
    /// Fit `retrieve.confidence` on a stratified subset of the suite, then check the fitted
    /// bands on a disjoint subset.
    Calibrate {
        #[arg(long)]
        suite: Option<PathBuf>,
        /// Queries to fit on, per family (families are weighted equally).
        #[arg(long, default_value_t = 300)]
        per_family: usize,
        /// Queries per family to check on, drawn from those not fitted on. 0 skips it.
        #[arg(long, default_value_t = 300)]
        holdout: usize,
        /// How often a `high` answer's top hit must be relevant.
        #[arg(long, default_value_t = 0.95)]
        high_precision: f64,
        /// Fit and check on these families only (default: all). Families whose gold set
        /// is every unit of an entity the alias stage filters to are answered by
        /// construction and say nothing about the scores.
        #[arg(long)]
        family: Vec<String>,
        /// Write the fitting samples (family, top1, entropy, answered) here as JSONL.
        #[arg(long)]
        samples: Option<PathBuf>,
    },
    /// Measure the lexical path: latency distribution, throughput and resident memory.
    Bench {
        /// Queries to run. Defaults to suite queries when --suite is given, else to unit
        /// titles drawn from the corpus.
        #[arg(long)]
        query: Vec<String>,
        /// Draw this many queries from a suite (stratified by family).
        #[arg(long)]
        suite: Option<PathBuf>,
        #[arg(long, default_value_t = 400)]
        suite_queries: usize,
        #[arg(long, default_value_t = 20)]
        iterations: usize,
        /// Write BENCH.md here.
        #[arg(long)]
        report: Option<PathBuf>,
        /// Write the report keys as JSON here.
        #[arg(long)]
        json: Option<PathBuf>,
    },
}

/// A UTF-8 console that reads escape sequences, with Ctrl-C delivered even when the parent
/// started this process ignoring it; a console that refuses keeps its settings.
#[cfg(windows)]
pub fn console() {
    use windows_sys::Win32::System::Console::{
        ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, STD_OUTPUT_HANDLE,
        SetConsoleCP, SetConsoleCtrlHandler, SetConsoleMode, SetConsoleOutputCP,
    };
    const UTF8: u32 = 65001;
    // SAFETY: plain calls on this process's own console; failures are ignored.
    unsafe {
        SetConsoleCtrlHandler(None, 0);
        SetConsoleOutputCP(UTF8);
        SetConsoleCP(UTF8);
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        let mut mode = 0;
        if GetConsoleMode(out, &mut mode) != 0 {
            SetConsoleMode(out, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
        }
    }
}

pub fn run(command: Command, path: Option<PathBuf>, host: Host) -> Result<()> {
    let folio = path
        .or_else(|| std::env::var_os(host.folio_env).map(PathBuf::from))
        .with_context(|| {
            format!(
                "no corpus given: pass --folio <path>, or set {}",
                host.folio_env
            )
        })?;
    let suite_path = |given: Option<PathBuf>| {
        given
            .or_else(|| std::env::var_os(host.suite_env).map(PathBuf::from))
            .with_context(|| {
                format!(
                    "no suite given: pass --suite <path>, or set {}",
                    host.suite_env
                )
            })
    };
    match command {
        Command::Inspect => inspect(&folio),
        Command::Search {
            query,
            top_k,
            as_person,
            template,
            person,
            page,
            exclude,
            mode,
        } => {
            let request = SearchRequest {
                query,
                mode: parse_mode(&mode)?,
                top_k,
                filters: Filters {
                    templates: template,
                    persons: person,
                    pages: page,
                },
                as_person,
                exclude,
                rerank: RerankPolicy::Auto,
            };
            search(&folio, &request)
        }
        Command::People {
            topic,
            among,
            exclude,
            k,
            all,
            crowd,
            solo,
            window,
            gap,
            plateau,
        } => {
            let mut p = FindPeople::default();
            p.crowd = crowd.unwrap_or(p.crowd);
            p.solo = solo.unwrap_or(p.solo);
            p.window = window.unwrap_or(p.window);
            p.gap = gap.unwrap_or(p.gap);
            p.plateau = plateau.unwrap_or(p.plateau);
            people(&folio, &topic, among, exclude, k, all, &p)
        }
        Command::Evaluate {
            suite,
            k,
            sample,
            compare_alias,
            json,
            markdown,
        } => evaluate(
            &folio,
            &suite_path(suite)?,
            k,
            sample,
            compare_alias,
            Output {
                name: host.name,
                json: json.as_deref(),
                markdown: markdown.as_deref(),
            },
        ),
        Command::Calibrate {
            suite,
            per_family,
            holdout,
            high_precision,
            family,
            samples,
        } => calibrate(
            &folio,
            &suite_path(suite)?,
            &Fit {
                per_family,
                holdout,
                high_precision,
                families: family,
            },
            samples.as_deref(),
        ),
        Command::Bench {
            query,
            suite,
            suite_queries,
            iterations,
            report,
            json,
        } => bench(
            &folio,
            query,
            suite.as_deref(),
            suite_queries,
            iterations,
            Output {
                name: host.name,
                json: json.as_deref(),
                markdown: report.as_deref(),
            },
        ),
    }
}

fn parse_mode(mode: &str) -> Result<SearchMode> {
    Ok(match mode {
        "auto" => SearchMode::Auto,
        "lexical" => SearchMode::Lexical,
        "hybrid" => SearchMode::Hybrid,
        "dense" => SearchMode::Dense,
        other => anyhow::bail!("unknown mode {other:?}: auto | lexical | hybrid | dense"),
    })
}

fn open_index(path: &Path) -> Result<Index> {
    Index::open(path, Retrieve::default()).with_context(|| format!("opening {}", path.display()))
}
