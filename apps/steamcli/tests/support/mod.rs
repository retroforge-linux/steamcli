//! Reading `--json` output (JSON Lines events) in the end-to-end tests.
#![allow(dead_code)] // each test binary uses a different part

use serde_json::Value;

pub fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Every event, one per line; panics on a line that isn't JSON.
pub fn events(stdout: &[u8]) -> Vec<Value> {
    text(stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .collect()
}

/// The last event, checked to be of `kind`.
pub fn last(stdout: &[u8], kind: &str) -> Value {
    let all = events(stdout);
    let last = all.last().cloned().unwrap_or(Value::Null);
    assert_eq!(last["type"], kind, "{all:?}");
    last
}

/// The data of the final `result` event.
pub fn result(stdout: &[u8]) -> Value {
    last(stdout, "result")["data"].clone()
}

/// The events of one type.
pub fn of_type(stdout: &[u8], kind: &str) -> Vec<Value> {
    events(stdout)
        .into_iter()
        .filter(|e| e["type"] == kind)
        .collect()
}
