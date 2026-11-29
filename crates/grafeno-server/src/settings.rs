//! The settings file edited in place, for `grafeno config get/set/unset`
//! and GQ's `SHOW SETTINGS` and `ALTER SERVER SET/RESET`: comments and
//! layout are kept, the result is read as the server reads it before it is
//! written, and the file is replaced in one step.
//!
//! Keys are dotted: `addr`, `maintenance.window`, `indexing.mode`. A table
//! is set whole with a map (`maintenance = {compact: 'window', …}`).
//! Secrets (the token, the cluster's secret) are never shown, and the token
//! is changed with `grafeno config token --rotate`, not here.

use std::path::Path;

use serde_json::{Map, Value as Json};

/// What reading a setting shows instead of a secret.
pub const HIDDEN: &str = "(hidden)";

/// Settings that are secrets: shown as [`HIDDEN`], not set here.
fn secret(key: &str) -> bool {
    matches!(key, "token" | "cluster.secret")
}

/// Whether a running server takes the setting at once (its maintenance);
/// the others are read when it starts.
pub fn live(key: &str) -> bool {
    key == "maintenance" || key.starts_with("maintenance.")
}

fn read(path: &Path) -> Result<toml_edit::DocumentMut, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    text.parse()
        .map_err(|error| format!("invalid {}: {error}", path.display()))
}

/// Every setting the file gives, as dotted keys (one level of tables) and
/// values, in the file's order; secrets hidden.
pub fn list(path: &Path) -> Result<Vec<(String, Json)>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let value: toml::Table =
        toml::from_str(&text).map_err(|error| format!("invalid {}: {error}", path.display()))?;
    let mut out = Vec::new();
    for (key, value) in value {
        match value {
            toml::Value::Table(table) => {
                for (inner, value) in table {
                    let dotted = format!("{key}.{inner}");
                    let value = shown(&dotted, value);
                    out.push((dotted, value));
                }
            }
            value => {
                let value = shown(&key, value);
                out.push((key, value));
            }
        }
    }
    Ok(out)
}

fn shown(key: &str, value: toml::Value) -> Json {
    if secret(key) {
        return Json::String(HIDDEN.into());
    }
    serde_json::to_value(value).unwrap_or(Json::Null)
}

/// The value of `key` in the file (a table as a map), or `None` when the
/// file does not give it.
pub fn get(path: &Path, key: &str) -> Result<Option<Json>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let mut value: toml::Value = toml::from_str::<toml::Table>(&text)
        .map(toml::Value::Table)
        .map_err(|error| format!("invalid {}: {error}", path.display()))?;
    for part in key.split('.') {
        match value.get(part) {
            Some(inner) => value = inner.clone(),
            None => return Ok(None),
        }
    }
    Ok(Some(shown(key, value)))
}

/// Sets `key` to `value` in the file at `path`, checks the whole file as
/// the server reads it, and writes it.
pub fn set(path: &Path, key: &str, value: &Json) -> Result<(), String> {
    if secret(key) {
        return Err(format!(
            "{key} is a secret: change the token with `grafeno config token --rotate`, the cluster's secret in the file or GRAFENO_CLUSTER_SECRET"
        ));
    }
    let parts = parts(key)?;
    let mut doc = read(path)?;
    let (last, tables) = parts.split_last().expect("a key has a part");
    let mut table = doc.as_table_mut();
    for part in tables {
        let item = table
            .entry(part)
            .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()));
        table = item
            .as_table_mut()
            .ok_or_else(|| format!("{part} is a value, not a table: it has no {last}"))?;
    }
    table.insert(last, item_of(value, tables.is_empty())?);
    write(path, &doc)
}

/// Takes `key` out of the file at `path` (its default applies again).
/// Returns whether the file had it.
pub fn unset(path: &Path, key: &str) -> Result<bool, String> {
    let parts = parts(key)?;
    let mut doc = read(path)?;
    let (last, tables) = parts.split_last().expect("a key has a part");
    let mut table = doc.as_table_mut();
    for part in tables {
        match table.get_mut(part).and_then(toml_edit::Item::as_table_mut) {
            Some(inner) => table = inner,
            None => return Ok(false),
        }
    }
    let removed = table.remove(last).is_some();
    // A table left empty goes too.
    if removed
        && let [section] = tables
        && doc
            .get(section)
            .and_then(toml_edit::Item::as_table)
            .is_some_and(toml_edit::Table::is_empty)
    {
        doc.remove(section);
    }
    if removed {
        write(path, &doc)?;
    }
    Ok(removed)
}

fn parts(key: &str) -> Result<Vec<&str>, String> {
    let parts: Vec<&str> = key.split('.').collect();
    if parts.iter().any(|part| part.is_empty()) || parts.len() > 2 {
        return Err(format!(
            "{key:?} is not a setting: a name (`addr`) or a section and a name (`maintenance.window`)"
        ));
    }
    Ok(parts)
}

/// A JSON value as a TOML item: a map at the top is a table (a section),
/// deeper an inline table.
fn item_of(value: &Json, top: bool) -> Result<toml_edit::Item, String> {
    if let (Json::Object(map), true) = (value, top) {
        let mut table = toml_edit::Table::new();
        for (key, value) in map {
            table.insert(key, toml_edit::Item::Value(value_of(value)?));
        }
        return Ok(toml_edit::Item::Table(table));
    }
    Ok(toml_edit::Item::Value(value_of(value)?))
}

fn value_of(value: &Json) -> Result<toml_edit::Value, String> {
    Ok(match value {
        Json::Null => return Err("a setting cannot be null: RESET (or unset) it".into()),
        Json::Bool(flag) => (*flag).into(),
        Json::Number(number) => match number.as_i64() {
            Some(int) => int.into(),
            None => number.as_f64().unwrap_or_default().into(),
        },
        Json::String(text) => text.as_str().into(),
        Json::Array(items) => {
            let mut array = toml_edit::Array::new();
            for item in items {
                array.push(value_of(item)?);
            }
            toml_edit::Value::Array(array)
        }
        Json::Object(map) => {
            let mut table = toml_edit::InlineTable::new();
            for (key, value) in map {
                table.insert(key, value_of(value)?);
            }
            toml_edit::Value::InlineTable(table)
        }
    })
}

/// Checks the document as the server reads its settings, then replaces the
/// file with it (written beside it first).
fn write(path: &Path, doc: &toml_edit::DocumentMut) -> Result<(), String> {
    let text = doc.to_string();
    let config: crate::config::Config =
        toml::from_str(&text).map_err(|error| format!("not taken: {error}"))?;
    config
        .maintenance
        .effective()
        .window()
        .map_err(|error| format!("not taken: {error}"))?;
    let partial = path.with_extension("toml.partial");
    std::fs::write(&partial, &text)
        .and_then(|()| std::fs::rename(&partial, path))
        .map_err(|error| {
            let _ = std::fs::remove_file(&partial);
            format!("cannot write {}: {error}", path.display())
        })
}

/// A map of every setting the file gives, for JSON answers.
pub fn as_map(settings: Vec<(String, Json)>) -> Map<String, Json> {
    settings.into_iter().collect()
}
