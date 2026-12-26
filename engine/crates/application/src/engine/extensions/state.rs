use super::*;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use world::plugin_state as data;

fn next(old: &Value, args: &Value) -> ExchangeResult {
    if args.get("expected") != Some(old) {
        return Err("conflict");
    }
    let value = args
        .get("data")
        .filter(|v| v.is_object() || v.is_null())
        .ok_or("invalid")?;
    if value.to_string().len() > data::MAX_BYTES {
        return Err("too_large");
    }
    Ok(value.clone())
}

impl Engine {
    pub(super) fn plugin_data(&self, p: &Principal, args: &Value, write: bool) -> ExchangeResult {
        match args["scope"].as_str().unwrap_or("session") {
            "save" => {
                let version = p.state_version.ok_or("permission")?;
                let w = self.w();
                data::without_wait(&w, || {
                    if write {
                        let Some(expected) = args.get("expected") else {
                            return Err(world::Error::Invalid("expected".into()));
                        };
                        let Some(value) = args.get("data") else {
                            return Err(world::Error::Invalid("data".into()));
                        };
                        data::replace(&w, &p.plugin, expected, version, value)?;
                    }
                    let record = data::read(&w, &p.plugin)?;
                    if record["version"]
                        .as_u64()
                        .is_some_and(|v| v > u64::from(version))
                    {
                        return Err(world::Error::Invalid("newer state".into()));
                    }
                    Ok(record)
                })
                .map_err(|_| "conflict")
            }
            "session" => {
                let mut run = self.extensions.run();
                let state = run.session.entry(identity(p)).or_default();
                if write {
                    *state = next(state, args)?
                }
                Ok(state.clone())
            }
            "local" if p.allows("action:plugin_state.local") => {
                self.local_data(&p.plugin, write.then_some(args), false)
            }
            _ => Err("permission"),
        }
    }

    fn local_data(&self, id: &str, args: Option<&Value>, clear: bool) -> ExchangeResult {
        let dir = self.home.root().join("plugin-data");
        fs::create_dir_all(&dir).map_err(|_| "unavailable")?;
        let path = dir.join(format!("{id}.json"));
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(".lock"))
            .map_err(|_| "unavailable")?;
        lock.try_lock().map_err(|_| "busy")?;
        if clear {
            if path.exists() {
                fs::remove_file(path).map_err(|_| "unavailable")?
            }
            return Ok(Value::Null);
        }
        let old = match fs::File::open(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Value::Null,
            Ok(file) => {
                let mut bytes = Vec::new();
                file.take(data::MAX_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| "unavailable")?;
                if bytes.len() > data::MAX_BYTES {
                    return Err("too_large");
                }
                serde_json::from_slice(&bytes).map_err(|_| "unavailable")?
            }
            _ => return Err("unavailable"),
        };
        let Some(args) = args else { return Ok(old) };
        let value = next(&old, args)?;
        let tmp = dir.join(format!(".{id}.tmp"));
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let _ = fs::remove_file(&tmp);
        let mut file = options.open(&tmp).map_err(|_| "unavailable")?;
        file.write_all(value.to_string().as_bytes())
            .map_err(|_| "unavailable")?;
        drop(file);
        fs::rename(tmp, path).map_err(|_| "unavailable")?;
        Ok(value)
    }

    pub(super) fn clear_plugin_data(&self, id: &str) -> ApiResult<()> {
        let key = format!("plugin_state.{id}");
        if !world::plugin_state::valid(id) {
            return Err(ApiError::NotFound);
        }
        let w = self.w();
        data::without_wait(&w, || {
            world::atomic(&w, |conn| {
                world::settings::unset(conn, &key)?;
                self.local_data(id, None, true)
                    .map_err(|_| world::Error::Invalid("local preferences unavailable".into()))?;
                Ok(())
            })
        })
        .map_err(world_err)?;
        drop(w);
        self.extensions
            .run()
            .session
            .retain(|(plugin, _), _| plugin != id);
        Ok(())
    }
}
