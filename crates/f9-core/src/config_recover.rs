//! Keeping the usable part of a configuration file, and merging two writers' changes.

use serde::Serialize;
use serde::de::DeserializeOwned;
use toml::{Table, Value};

/// Fields that identify an entry of a list across two versions of a file.
const IDENTITY_FIELDS: [&str; 5] = ["value", "location", "name", "mask", "label"];

/// Applies the values of `file` to the defaults one at a time, returning those that did not fit.
pub(crate) fn salvage<T>(file: &Table) -> (T, Vec<String>)
where
    T: Default + Serialize + DeserializeOwned,
{
    let mut rejected = Vec::new();
    let mut accepted = Value::try_from(T::default()).unwrap_or_else(|_| Value::Table(Table::new()));
    apply::<T>(&mut accepted, &mut Vec::new(), file, &mut rejected);
    (accepted.try_into().unwrap_or_default(), rejected)
}

fn fits<T: DeserializeOwned>(candidate: &Value) -> bool {
    candidate.clone().try_into::<T>().is_ok()
}

fn put(root: &mut Value, path: &[String], value: Value) {
    let Some((last, parents)) = path.split_last() else {
        return;
    };
    let mut node = root;
    for key in parents {
        let Some(next) = node.get_mut(key) else {
            return;
        };
        node = next;
    }
    if let Some(table) = node.as_table_mut() {
        table.insert(last.clone(), value);
    }
}

fn apply<T: DeserializeOwned>(
    root: &mut Value,
    path: &mut Vec<String>,
    incoming: &Table,
    rejected: &mut Vec<String>,
) {
    for (key, value) in incoming {
        path.push(key.clone());
        let mut candidate = root.clone();
        put(&mut candidate, path, value.clone());
        if fits::<T>(&candidate) {
            *root = candidate;
        } else {
            match value {
                Value::Table(table) => {
                    let exists = path
                        .iter()
                        .try_fold(&*root, |node, key| node.get(key))
                        .is_some_and(Value::is_table);
                    if exists {
                        apply::<T>(root, path, table, rejected);
                    } else {
                        rejected.push(path.join("."));
                    }
                }
                Value::Array(items) => apply_list::<T>(root, path, items, rejected),
                _ => rejected.push(path.join(".")),
            }
        }
        path.pop();
    }
}

/// Keeps each list entry that fits, without its unusable fields where that is enough.
fn apply_list<T: DeserializeOwned>(
    root: &mut Value,
    path: &[String],
    items: &[Value],
    rejected: &mut Vec<String>,
) {
    let mut kept = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let mut variants = vec![item.clone()];
        if let Value::Table(table) = item {
            variants.extend(table.keys().map(|key| {
                let mut table = table.clone();
                table.remove(key);
                Value::Table(table)
            }));
        }
        let usable = variants.into_iter().enumerate().find_map(|(at, variant)| {
            let mut list = kept.clone();
            list.push(variant.clone());
            let mut candidate = root.clone();
            put(&mut candidate, path, Value::Array(list));
            fits::<T>(&candidate).then_some((at, variant))
        });
        match usable {
            Some((at, variant)) => {
                if at > 0 {
                    rejected.push(format!("{}[{index}]", path.join(".")));
                }
                kept.push(variant);
            }
            None => rejected.push(format!("{}[{index}]", path.join("."))),
        }
    }
    put(root, path, Value::Array(kept));
}

/// Three-way merge: what `ours` changed since `base` wins, everything else follows `theirs`.
pub(crate) fn merge(base: Option<&Value>, ours: &Value, theirs: &Value) -> Value {
    match (ours, theirs) {
        (Value::Table(ours), Value::Table(theirs)) => {
            let base = base.and_then(Value::as_table);
            let mut merged = Table::new();
            for (key, value) in ours {
                let before = base.and_then(|base| base.get(key));
                merged.insert(
                    key.clone(),
                    match theirs.get(key) {
                        Some(other) => merge(before, value, other),
                        None => value.clone(),
                    },
                );
            }
            for (key, value) in theirs {
                if !ours.contains_key(key) && base.is_none_or(|base| !base.contains_key(key)) {
                    merged.insert(key.clone(), value.clone());
                }
            }
            Value::Table(merged)
        }
        (Value::Array(ours), Value::Array(theirs)) => {
            let base = base
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice);
            Value::Array(merge_list(base, ours, theirs))
        }
        _ if base == Some(ours) => theirs.clone(),
        _ => ours.clone(),
    }
}

fn identity(item: &Value) -> Value {
    IDENTITY_FIELDS
        .iter()
        .find_map(|field| item.get(field))
        .unwrap_or(item)
        .clone()
}

fn merge_list(base: &[Value], ours: &[Value], theirs: &[Value]) -> Vec<Value> {
    let find =
        |list: &[Value], key: &Value| list.iter().find(|item| identity(item) == *key).cloned();
    let mut merged = Vec::new();
    for item in ours {
        let key = identity(item);
        let unchanged = find(base, &key).as_ref() == Some(item);
        match find(theirs, &key) {
            Some(other) if unchanged => merged.push(other),
            None if unchanged => {}
            _ => merged.push(item.clone()),
        }
    }
    for item in theirs {
        let key = identity(item);
        if find(ours, &key).is_none() && find(base, &key).is_none() {
            merged.push(item.clone());
        }
    }
    merged
}
