use std::path::PathBuf;

/// Everything that can go wrong opening or reading a corpus.
///
/// The two interesting variants are `UnknownFormat` and `UnmetRequirement`, because they
/// exist to make the reader **refuse** rather than degrade. A corpus is a file someone
/// downloaded; the failure mode worth engineering against is not a crash but a silent
/// half-working state that produces slightly wrong answers forever.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no corpus at {0}")]
    Missing(PathBuf),

    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("malformed manifest key {key}: {source}")]
    Manifest {
        key: &'static str,
        #[source]
        source: serde_json::Error,
    },

    #[error("manifest is missing the required key `{0}`; this is not a corpus this build can read")]
    MissingKey(&'static str),

    /// A part every corpus needs: the unit table or its lexical index.
    #[error("corpus is missing the required table `{0}`")]
    MissingTable(&'static str),

    /// A required column of a table the corpus does carry.
    #[error("corpus table `{table}` is missing the required column `{column}`")]
    MissingColumn {
        table: &'static str,
        column: &'static str,
    },

    /// The corpus was written by a different forge generation. Refusing is correct: a
    /// format bump means a column changed meaning, and guessing at the new meaning is how a reader starts
    /// answering questions wrongly without anyone noticing.
    #[error(
        "corpus format version {found} is not supported (this build reads {supported}); \
         use an engine and a corpus built for the same format"
    )]
    UnknownFormat { found: i64, supported: i64 },

    /// The corpus declares an obligation this build does not implement.
    ///
    /// Units are stored once, so `neighbor_expand` means "widen a ranked hit to its
    /// neighbours or you will serve truncated context". A reader that ignores that
    /// returns answers which look complete and are not — the exact class of failure the
    /// declaration exists to prevent, so it is fatal rather than a warning.
    #[error("corpus requires capability {requirement:?}, which this build does not implement")]
    UnmetRequirement { requirement: String },
}

impl Error {
    /// The required part a refused corpus lacks, as a short name (`chunks_fts`,
    /// `chunks.page`, `manifest.format_version`); `None` for any other failure.
    pub fn missing_part(&self) -> Option<String> {
        match self {
            Error::MissingTable(table) => Some((*table).to_owned()),
            Error::MissingColumn { table, column } => Some(format!("{table}.{column}")),
            Error::MissingKey(key) => Some(format!("manifest.{key}")),
            Error::Manifest { key, .. } if *key == "format_version" => {
                Some(format!("manifest.{key}"))
            }
            _ => None,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;
