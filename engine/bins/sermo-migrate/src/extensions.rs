//! Historical steps rebuild some tables. Preserve additive, writable fields
//! on surviving rows by primary key without importing any executable DDL.

use crate::ladder::{self, Family, Source};
use rusqlite::{Connection, Result};

pub struct Extra {
    table: String,
    keys: Vec<String>,
    columns: Vec<(String, String)>,
}

pub fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn columns(db: &Connection, table: &str) -> Result<Vec<String>> {
    db.prepare("SELECT name FROM pragma_table_info(?1)")?
        .query_map([table], |r| r.get(0))?
        .collect()
}

/// Compare with the exact released layout. Retired fields like fact.about_ref
/// must never be mistaken for extensions.
pub fn capture(db: &Connection, source: Source) -> Result<Vec<Extra>> {
    if source.schema > ladder::REQUEST_BRIDGE_TO {
        return Ok(Vec::new());
    }
    let mut old = Connection::open_in_memory()?;
    match source.family {
        Family::Ladder => ladder::climb_to(&mut old, 0, source.schema)?,
        Family::Request => {
            for step in ladder::REQUEST_FAMILY.iter().take(source.schema as usize) {
                old.execute_batch(step)?;
            }
        }
    }
    let current = Connection::open_in_memory()?;
    current.execute_batch(world::SCHEMA)?;
    let mut extras = Vec::new();
    for table in crate::rules::tables(&current)? {
        if source.family == Family::Ladder && !matches!(table.as_str(), "seed" | "session" | "fact")
        {
            continue;
        }
        let known = columns(&old, &table)?;
        if known.is_empty() {
            continue;
        }
        let target = columns(&current, &table)?;
        let mut fields = Vec::new();
        let mut stmt =
            db.prepare("SELECT name, type FROM pragma_table_xinfo(?1) WHERE hidden=0")?;
        let mut rows = stmt.query([&table])?;
        while let Some(row) = rows.next()? {
            let name: String = row.get(0)?;
            if known.contains(&name) || target.contains(&name) {
                continue;
            }
            let ty: String = row.get(1)?;
            let ty = match ty.as_str() {
                "INTEGER" | "REAL" | "TEXT" | "BLOB" | "INT" => ty,
                _ => "ANY".to_owned(),
            };
            fields.push((ident(&name), ty));
        }
        if fields.is_empty() {
            continue;
        }
        let keys = current
            .prepare("SELECT name FROM pragma_table_info(?1) WHERE pk>0 ORDER BY pk")?
            .query_map([&table], |r| r.get::<_, String>(0))?
            .map(|k| k.map(|name| ident(&name)))
            .collect::<Result<Vec<_>>>()?;
        let select = keys
            .iter()
            .chain(fields.iter().map(|(name, _)| name))
            .cloned()
            .collect::<Vec<_>>()
            .join(",");
        db.execute_batch(&format!(
            "CREATE TEMP TABLE extra_{table} AS SELECT {select} FROM main.{table}"
        ))?;
        extras.push(Extra {
            table,
            keys,
            columns: fields,
        });
    }
    Ok(extras)
}

pub fn restore(db: &Connection, extras: Vec<Extra>) -> Result<()> {
    for Extra {
        table,
        keys,
        columns,
    } in extras
    {
        let mut assignments = Vec::new();
        for (name, ty) in columns {
            db.execute_batch(&format!("ALTER TABLE main.{table} ADD COLUMN {name} {ty}"))?;
            assignments.push(format!("{name}=src.{name}"));
        }
        let filter = keys
            .iter()
            .map(|k| format!("dest.{k}=src.{k}"))
            .collect::<Vec<_>>()
            .join(" AND ");
        let set = assignments.join(",");
        db.execute_batch(&format!(
            "UPDATE main.{table} AS dest SET {set} FROM temp.extra_{table} AS src WHERE {filter};
                                   DROP TABLE temp.extra_{table}"
        ))?;
    }
    Ok(())
}
