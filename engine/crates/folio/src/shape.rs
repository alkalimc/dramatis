//! What a corpus must contain, and what it may leave out.
//!
//! A corpus built by someone else's pack need not carry every table or column the reference
//! pack writes. [`conform`] runs once at open and gives the connection the full shape the
//! readers query: a missing optional table becomes an empty one, a missing optional column
//! reads as its default. The file itself is never touched; the stand-ins live in the
//! connection's private `temp` schema, which SQLite resolves before `main`.
//!
//! What is **required** is small: the `manifest` table with a supported `format_version`,
//! `chunks` (with `id`, `ord`, `template`, `page`, `text`) and the lexical index
//! `chunks_fts`. Without those there is nothing to search, and opening refuses with a message
//! naming the missing part.

use rusqlite::Connection;

use crate::error::{Error, Result};

/// A table the readers query, and the columns it may or must have.
struct Table {
    name: &'static str,
    /// Without it the corpus is refused. Otherwise an absent table reads as an empty one.
    required: bool,
    /// Columns that must exist when the table does.
    must: &'static [&'static str],
    /// `(column, SQL type, default expression)`: absent columns read as the default.
    may: &'static [(&'static str, &'static str, &'static str)],
}

const TABLES: &[Table] = &[
    Table {
        name: "chunks",
        required: true,
        must: &["id", "ord", "template", "page", "text"],
        may: &[
            ("revid", "INTEGER", "NULL"),
            ("title", "TEXT", "NULL"),
            ("header", "TEXT", "NULL"),
            ("chars", "INTEGER", "length(text)"),
            ("span_of", "TEXT", "NULL"),
            ("span_from", "INTEGER", "NULL"),
            ("span_to", "INTEGER", "NULL"),
        ],
    },
    Table {
        name: "persons",
        required: false,
        must: &["person_id"],
        may: &[
            ("primary_page", "TEXT", "person_id"),
            ("display", "TEXT", "person_id"),
            ("forms", "TEXT", "'[]'"),
            ("facets", "TEXT", "'{}'"),
            ("material", "INTEGER", "0"),
            ("persona_confidence", "REAL", "0.0"),
            ("birthday", "TEXT", "NULL"),
        ],
    },
    Table {
        name: "unit_persons",
        required: false,
        must: &["chunk_id", "person_id"],
        may: &[],
    },
    Table {
        name: "cooccur",
        required: false,
        must: &["a", "b", "scenes"],
        may: &[],
    },
    Table {
        name: "knowledge_scope",
        required: false,
        must: &["person_id", "chunk_id", "kind"],
        may: &[],
    },
    Table {
        name: "topic_terms",
        required: false,
        must: &["person_id", "term"],
        may: &[],
    },
    Table {
        name: "aliases",
        required: false,
        must: &["alias", "target", "kind"],
        may: &[],
    },
    Table {
        name: "prompts",
        required: false,
        must: &["subject", "slot", "body"],
        may: &[],
    },
    Table {
        name: "template_stats",
        required: false,
        must: &["template", "count", "chars_p50", "chars_p95", "chars_max"],
        may: &[],
    },
];

/// Column names of a table in `main`, or `None` when it does not exist.
fn columns(conn: &Connection, table: &str) -> Result<Option<Vec<String>>> {
    let mut stmt = conn.prepare("SELECT name FROM pragma_table_info(?1, 'main')")?;
    let names = stmt
        .query_map([table], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((!names.is_empty()).then_some(names))
}

/// Whether `name` is a table (or virtual table) of the file.
fn exists(conn: &Connection, name: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_master WHERE name = ?1 AND type = 'table')",
        [name],
        |r| r.get(0),
    )?)
}

/// Check the required parts and stand in for the optional ones.
pub fn conform(conn: &Connection) -> Result<()> {
    if !exists(conn, "chunks_fts")? {
        return Err(Error::MissingTable("chunks_fts"));
    }
    for table in TABLES {
        let have = columns(conn, table.name)?;
        let Some(have) = have else {
            if table.required {
                return Err(Error::MissingTable(table.name));
            }
            let cols = table
                .must
                .iter()
                .map(|c| format!("{c} {}", sql_type(table, c)))
                .chain(table.may.iter().map(|(c, t, _)| format!("{c} {t}")))
                .collect::<Vec<_>>()
                .join(", ");
            conn.execute_batch(&format!("CREATE TEMP TABLE {} ({cols})", table.name))?;
            continue;
        };
        if let Some(column) = table.must.iter().find(|c| !have.iter().any(|h| h == *c)) {
            return Err(Error::MissingColumn {
                table: table.name,
                column,
            });
        }
        if table
            .may
            .iter()
            .all(|(c, _, _)| have.iter().any(|h| h == c))
        {
            continue;
        }
        // Some optional columns are absent: a temp view of the same name supplies them.
        let select = table
            .must
            .iter()
            .map(|c| (*c).to_string())
            .chain(table.may.iter().map(|(c, _, default)| {
                if have.iter().any(|h| h == c) {
                    (*c).to_string()
                } else {
                    format!("{default} AS {c}")
                }
            }))
            .collect::<Vec<_>>()
            .join(", ");
        conn.execute_batch(&format!(
            "CREATE TEMP VIEW {name} AS SELECT {select} FROM main.{name}",
            name = table.name
        ))?;
    }
    Ok(())
}

fn sql_type(table: &Table, column: &str) -> &'static str {
    table
        .may
        .iter()
        .find(|(c, _, _)| *c == column)
        .map(|(_, t, _)| *t)
        .unwrap_or(match column {
            "scenes" | "count" | "chars_p50" | "chars_p95" | "chars_max" => "INTEGER",
            _ => "TEXT",
        })
}
