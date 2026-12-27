//! The chart's numbers are the binary's numbers (background plan, stage H4).
//!
//! Each range and each bound is stated twice: once in `chart/`, once in this
//! crate or a crate it pins. This file holds the two together. It reads the
//! chart as text and JSON and needs no helm, because CI's `cargo test` job
//! carries none. The render criteria are `scripts/tests/test_chart.py`.
//!
//! Every number is also pinned by a LITERAL (ADR-0599): a test that routed
//! both sides through one constant would stay green through any change to it.

use std::collections::HashMap;
use std::path::PathBuf;

use serde_json::Value;
use yadgar_heat::knobs;
use yadgar_heat::schedule::TICK;
use yadgar_lifecycle::DRAIN_BUDGET;

fn read(relative: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(relative);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|why| panic!("{} must be readable: {why}", path.display()))
}

fn schema() -> Value {
    serde_json::from_str(&read("chart/values.schema.json"))
        .expect("chart/values.schema.json must be valid JSON")
}

fn property<'a>(schema: &'a Value, path: &str) -> &'a Value {
    let mut node = schema;
    for part in path.split('.') {
        node = &node["properties"][part];
    }
    assert!(!node.is_null(), "the schema declares no `{path}`");
    node
}

fn integer_range(schema: &Value, path: &str) -> (u64, u64) {
    let node = property(schema, path);
    assert_eq!(node["type"], "integer", "{path} must be an integer");
    (
        node["minimum"]
            .as_u64()
            .unwrap_or_else(|| panic!("{path}: minimum")),
        node["maximum"]
            .as_u64()
            .unwrap_or_else(|| panic!("{path}: maximum")),
    )
}

/// The `required` list of the block that holds `path`, or the top level's.
fn required_in_block(schema: &Value, path: &str) -> Vec<String> {
    let (block, _) = path.rsplit_once('.').unwrap_or(("", path));
    let node = if block.is_empty() {
        schema
    } else {
        property(schema, block)
    };
    node["required"]
        .as_array()
        .map(|list| {
            list.iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// A complete, valid set of heat's own knobs, as the chart's defaults render it.
fn valid() -> HashMap<&'static str, String> {
    HashMap::from([
        ("MEMORY_HOST", "memory".to_string()),
        ("MEMORY_PORT", "50052".to_string()),
        ("DECAY_FACTOR", "0.988".to_string()),
        ("SCHEDULE_HOUR_UTC", "2".to_string()),
        ("BATCH_SIZE", "500".to_string()),
        ("LEASE_SECONDS", "120".to_string()),
    ])
}

fn binary_accepts(env: &'static str, value: &str) -> bool {
    let mut vars = valid();
    vars.insert(env, value.to_string());
    knobs::from_lookup(|key| vars.get(key).cloned()).is_ok()
}

/// The plan's Knobs table, for the integer knobs: env, chart value, range.
const INTEGER_KNOBS: [(&str, &str, u64, u64); 4] = [
    ("MEMORY_PORT", "memory.port", 1, 65535),
    ("SCHEDULE_HOUR_UTC", "schedule.hourUtc", 0, 23),
    ("BATCH_SIZE", "batch.size", 1, 1000),
    ("LEASE_SECONDS", "lease.ttlSeconds", 30, 3600),
];

/// Criterion 1: each DEFAULT-OK knob has the Knobs table's range, and the
/// binary accepts exactly that range.
#[test]
fn each_integer_knob_s_schema_range_is_the_binary_s() {
    let s = schema();
    for (env, path, min, max) in INTEGER_KNOBS {
        assert_eq!(integer_range(&s, path), (min, max), "{path}");
        assert!(binary_accepts(env, &min.to_string()), "{env}={min}");
        assert!(binary_accepts(env, &max.to_string()), "{env}={max}");
        assert!(
            !binary_accepts(env, &(max + 1).to_string()),
            "{env}={}",
            max + 1
        );
        if min > 0 {
            assert!(
                !binary_accepts(env, &(min - 1).to_string()),
                "{env}={}",
                min - 1
            );
        }
    }
}

/// Criterion 1: every DEFAULT-OK knob is in no `required` list (ADR-1143 6(b)).
#[test]
fn no_default_ok_knob_is_schema_required() {
    let s = schema();
    for path in [
        "memory.host",
        "memory.port",
        "memory.requestTimeoutSeconds",
        "schedule.hourUtc",
        "batch.size",
        "lease.ttlSeconds",
        "heatDb.host",
        "heatDb.port",
        "heatDb.requestTimeoutSeconds",
    ] {
        let leaf = path.rsplit('.').next().unwrap();
        assert!(
            !required_in_block(&s, path).contains(&leaf.to_string()),
            "{path} is DEFAULT-OK and must be in no `required` list"
        );
    }
}

/// Criterion 1: `decay.factor` is REQUIRED: in its block's `required` list,
/// with the binary's open interval (0, 1), and no key in `values.yaml`.
#[test]
fn decay_factor_is_required_with_no_default() {
    let s = schema();
    assert!(required_in_block(&s, "decay.factor").contains(&"factor".to_string()));
    let node = property(&s, "decay.factor");
    assert_eq!(node["type"], "number");
    assert_eq!(node["exclusiveMinimum"], 0);
    assert_eq!(node["exclusiveMaximum"], 1);
    assert!(!binary_accepts("DECAY_FACTOR", "0"));
    assert!(!binary_accepts("DECAY_FACTOR", "1"));
    assert!(binary_accepts("DECAY_FACTOR", "0.988"));

    let values = read("chart/values.yaml");
    assert!(
        !values
            .lines()
            .any(|line| line.trim_start().starts_with("factor:")),
        "chart/values.yaml must hold no `factor:` key (OR7 (a))"
    );
}

/// Both request timeouts are bounded by the dial this crate pins, 14 to 59.
#[test]
fn both_request_timeout_ranges_are_the_dial_s() {
    let s = schema();
    for path in [
        "memory.requestTimeoutSeconds",
        "heatDb.requestTimeoutSeconds",
    ] {
        let (min, max) = integer_range(&s, path);
        assert_eq!(min, yadgar_dial::min_request_timeout().as_secs(), "{path}");
        assert_eq!(max, yadgar_dial::max_request_timeout().as_secs(), "{path}");
        assert_eq!((min, max), (14, 59), "{path}");
    }
}

/// The grace period's render check names DRAIN_BUDGET as the literal 25.
#[test]
fn the_grace_period_check_uses_the_drain_budget_this_binary_pins() {
    let checks = read("chart/templates/render-checks.yaml");
    assert!(
        checks.contains("add $preStop 25 5"),
        "render-checks.yaml must sum preStop + 25 (DRAIN_BUDGET) + 5 (exit margin)"
    );
    assert_eq!(DRAIN_BUDGET.as_secs(), 25);
}

/// The idle-holder check names heat's TICK as the literal 20.
#[test]
fn the_idle_holder_check_uses_this_binary_s_tick() {
    let checks = read("chart/templates/render-checks.yaml");
    assert!(
        checks.contains("add 20 $heatDbTimeout"),
        "render-checks.yaml must add 20 (TICK) to heatDb.requestTimeoutSeconds"
    );
    assert_eq!(TICK.as_secs(), 20);
}

/// The default grace period meets the sum the render check enforces.
#[test]
fn the_default_grace_period_covers_the_drain_and_the_release() {
    let values = read("chart/values.yaml");
    let top = |key: &str| -> u64 {
        let found: Vec<u64> = values
            .lines()
            .filter_map(|line| line.strip_prefix(key)?.strip_prefix(':'))
            .map(|rest| rest.split('#').next().unwrap().trim().parse().unwrap())
            .collect();
        assert_eq!(found.len(), 1, "exactly one top-level `{key}:`");
        found[0]
    };
    let grace = top("terminationGracePeriodSeconds");
    let pre_stop = top("preStopSleepSeconds");
    assert_eq!((grace, pre_stop), (49, 5));
    // 14: heatDb.requestTimeoutSeconds, the dial's floor and the chart default.
    assert_eq!(grace, pre_stop + DRAIN_BUDGET.as_secs() + 5 + 14);
}
