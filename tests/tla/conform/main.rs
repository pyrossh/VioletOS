//! Plays what the TLA+ models say against the shipped code (tests/tla/README.md).
//!
//! TLC prints a table for a model: every state it reached, the state before and the step
//! from there, and what each request must do in it: its writes in order and its answer
//! (`*Table.tla`). This program brings the shipped code, pulled in by `#[path]`, to every
//! one of these states the way the model got there, power cuts included, makes every
//! request in it, and stops at the first difference.
//!
//!   conform MODEL TABLE
#![allow(dead_code, unused_attributes, unused_imports)]
extern crate alloc;
/// The Open Runtime's log line: none here.
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {{
        let _ = format_args!($($arg)*);
    }};
}

#[path = "../../../services/storage/blockdev.rs"]
mod blockdev;
#[path = "../../../services/storage/crypt/mod.rs"]
mod crypt;
#[path = "../../../system/package-manager/ota.rs"]
mod ota;
#[path = "../../../runtime/protocol.rs"]
mod protocol;
#[path = "../../../targets/moto-g-play-2024/slot_health.rs"]
mod slot_health;
#[path = "../../../services/storage/slotwrite.rs"]
mod slotwrite;

mod boot;
mod calls;
mod consent;
mod journal;
mod memory;
mod packages;
mod value;
mod vault;
mod window;

use value::Value;

/// One line of a table.
pub struct Row {
    /// The row before and the step from there; none for the first.
    pub from: Option<(usize, Value)>,
    /// The state, as the model sees it.
    pub state: Vec<Value>,
    /// What each request does in it.
    pub does: Vec<Value>,
}

/// The table, with the model's numbers for its states turned into places in it.
fn table(text: &str) -> Vec<Row> {
    let mut place = std::collections::HashMap::new();
    let mut rows = vec![];
    for v in text.lines().filter_map(value::line) {
        let Value::Tuple(mut v) = v else { panic!("a row is a tuple") };
        let does = v.pop().unwrap().list().to_vec();
        let state = v.split_off(2);
        place.insert(v[0].int(), rows.len());
        let from = match v[1].list() {
            [] => None,
            [before, step] => Some((place[&before.int()], step.clone())),
            other => panic!("from {other:?}"),
        };
        rows.push(Row { from, state, does });
    }
    rows
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, model, file] = &args[..] else { panic!("conform MODEL TABLE") };
    let rows = table(&std::fs::read_to_string(file).unwrap());
    assert!(!rows.is_empty(), "{file} holds no table");
    journal::check();
    let requests: usize = match model.as_str() {
        "boot-moto-g-play" => boot::play(&rows, true),
        "boot-moto-g-pure" => boot::play(&rows, false),
        "vault" => vault::play(&rows),
        "packages" => packages::play(&rows),
        "consent" => consent::play(&rows),
        "memory" => memory::play(&rows),
        "calls" => calls::play(&rows),
        "window" => window::play(&rows),
        _ => panic!("no such model: {model}"),
    };
    println!("{model}: the shipped code does what the model says: {requests} requests in {} states", rows.len());
}
