//! Portable, optional plugin preferences. Keep unknown schemas on export and migration.
//! A caller supplies the trusted manifest identity, never a key from a plugin response.
use crate::{Connection, Error, Result, atomic, settings};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};

const PREFIX: &str = "plugin_state.";
pub const MAX_BYTES: usize = 8192;

pub fn valid(id: &str) -> bool {
    (1..=32).contains(&id.len())
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(crate) fn reserved(key: &str) -> bool {
    key.strip_prefix(PREFIX).is_some_and(valid)
}

fn invalid() -> Error {
    Error::Invalid("unavailable plugin state".into())
}

/// Never spend a turn's timeout waiting for a preference write. The caller
/// owns this SQLite connection exclusively for this operation.
pub fn without_wait<T>(db: &Connection, f: impl FnOnce() -> Result<T>) -> Result<T> {
    use std::time::Duration;
    struct Restore<'a>(&'a Connection, Duration);
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            let _ = self.0.busy_timeout(self.1);
        }
    }
    let previous: u64 = db.pragma_query_value(None, "busy_timeout", |row| row.get(0))?;
    let _restore = Restore(db, Duration::from_millis(previous));
    db.busy_timeout(Duration::ZERO)?;
    f()
}

/// Remove this plugin's portable state even if its old payload is unreadable.
pub fn clear(db: &Connection, id: &str) -> Result<()> {
    if !valid(id) {
        return Err(invalid());
    }
    settings::unset(db, &format!("{PREFIX}{id}"))
}

/// Never allocate an oversized or corrupt imported payload.
pub fn read(db: &Connection, id: &str) -> Result<Value> {
    if !valid(id) {
        return Err(invalid());
    }
    let row: Option<Option<String>> = db.query_row(
        "SELECT CASE WHEN length(CAST(value AS BLOB)) <= ?2 THEN value END FROM settings WHERE key = ?1",
        (format!("{PREFIX}{id}"), MAX_BYTES), |r| r.get(0)
    ).optional()?;
    let Some(row) = row else {
        return Ok(Value::Null);
    };
    let v: Value = serde_json::from_str(&row.ok_or_else(invalid)?)?;
    if v["version"]
        .as_u64()
        .is_none_or(|n| !(1..=65535).contains(&n))
        || !v["data"].is_object()
    {
        return Err(invalid());
    }
    Ok(v)
}

/// Compare the original value under a write lock. Another client or channel
/// updating this preference while the process was responding wins the race.
pub fn replace(
    db: &Connection,
    id: &str,
    expected: &Value,
    version: u16,
    data: &Value,
) -> Result<()> {
    if version == 0
        || (!data.is_object() && !data.is_null())
        || expected["version"]
            .as_u64()
            .is_some_and(|n| n > u64::from(version))
    {
        return Err(invalid());
    }
    let key = format!("{PREFIX}{id}");
    atomic(db, |db| {
        if read(db, id)? != *expected {
            return Err(invalid());
        }
        if data.is_null() {
            return settings::unset(db, &key);
        }
        // The plugin owns data. Carry optional envelope fields through
        // without interpreting them or relaxing version checks.
        let mut record = expected.clone();
        record["version"] = json!(version);
        record["data"] = data.clone();
        let encoded = serde_json::to_vec(&record)?;
        if encoded.len() > MAX_BYTES || serde_json::from_slice::<Value>(&encoded).is_err() {
            return Err(invalid());
        }
        settings::set(db, &key, &record)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_envelope_fields_survive_an_update() {
        let db = crate::World::in_memory().unwrap();
        let old = json!({"version":1, "data":{}, "future":{"flag":true}});
        settings::set(&db, "plugin_state.demo", &old).unwrap();
        replace(&db, "demo", &old, 1, &json!({"choice":1})).unwrap();
        assert_eq!(read(&db, "demo").unwrap()["future"], old["future"]);
    }

    #[test]
    fn a_busy_save_skips_the_update_and_restores_its_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        let db = crate::World::open(&path).unwrap();
        let other = crate::World::open(&path).unwrap();
        let timeout = || {
            db.pragma_query_value(None, "busy_timeout", |r| r.get::<_, u64>(0))
                .unwrap()
        };
        let normal = timeout();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let update = without_wait(&db, || {
            assert_eq!(timeout(), 0);
            replace(&db, "a", &Value::Null, 1, &json!({}))
        });
        assert!(update.is_err());
        assert_eq!(timeout(), normal);
        other.execute_batch("ROLLBACK").unwrap();
        assert!(read(&db, "a").unwrap().is_null());
    }

    #[test]
    fn isolated_versioned_and_bounded_across_saves() {
        let open = || {
            let db = Connection::open_in_memory().unwrap();
            db.execute_batch(crate::SCHEMA).unwrap();
            db
        };
        let db = open();
        let data = json!({"choice": "blue"});
        replace(&db, "a", &Value::Null, 1, &data).unwrap();
        let old = read(&db, "a").unwrap();
        assert_eq!(old, json!({"version":1,"data":data}));
        assert!(read(&db, "b").unwrap().is_null());
        assert!(read(&open(), "a").unwrap().is_null());
        assert!(settings::is_known("plugin_state.a"));
        assert!(replace(&db, "../a", &Value::Null, 1, &data).is_err());
        assert!(replace(&db, "a", &old, 2, &json!({"x":"x".repeat(MAX_BYTES)})).is_err());
        assert_eq!(read(&db, "a").unwrap(), old);
        replace(&db, "a", &old, 2, &json!({})).unwrap();
        assert!(replace(&db, "a", &old, 2, &data).is_err());
        let next = read(&db, "a").unwrap();
        assert!(replace(&db, "a", &next, 1, &Value::Null).is_err());
        replace(&db, "a", &next, 2, &Value::Null).unwrap();
        assert!(read(&db, "a").unwrap().is_null());
        settings::set(&db, "plugin_state.a", &json!({"bad":true})).unwrap();
        assert!(replace(&db, "a", &Value::Null, 1, &data).is_err());
    }
}
