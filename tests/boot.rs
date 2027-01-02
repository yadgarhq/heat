//! Stage H1 of `plans/the-background-modules.md` (yadgarhq/docs): heat's boot.
//!
//! - Each of the seven knobs of the plan's Knobs table, unset, empty or
//!   outside its range, refuses the boot, and the refusal names the knob.
//! - heat owns no `-db`: the lock file holds neither `yadgar-store` nor `sqlx`.
//! - SIGTERM drains and exits 0 within the drain budget.
//! - Stage H3: the heat-db switch and its knobs refuse the boot naming them.
//!
//! The refusals run the REAL binary through the harness in `support`, so they
//! test the boot `main` runs, not a copy of it. The boundary rows also go
//! through `yadgar_heat::knobs::from_lookup`, the one reader `main` calls.

mod support;

use std::os::unix::process::ExitStatusExt;

use support::{
    cleartext_env, describe, mountinfo, run_to_exit, run_to_exit_with_document, Booted, MARGIN,
};
use yadgar_heat::knobs::{self, Knobs};
use yadgar_lifecycle::DRAIN_BUDGET;

/// The seven knobs of the plan's Knobs table (H1, criterion 1).
const KNOBS: [&str; 7] = [
    "MEMORY_HOST",
    "MEMORY_PORT",
    "MEMORY_REQUEST_TIMEOUT_SECONDS",
    "DECAY_FACTOR",
    "SCHEDULE_HOUR_UTC",
    "BATCH_SIZE",
    "LEASE_SECONDS",
];

/// The cleartext environment with `key` removed, or set to `value`.
fn env_with(key: &str, value: Option<&'static str>) -> Vec<(&'static str, &'static str)> {
    let mut vars: Vec<_> = cleartext_env()
        .into_iter()
        .filter(|(k, _)| *k != key)
        .collect();
    if let Some(value) = value {
        let key: &'static str = KNOBS
            .iter()
            .copied()
            .find(|k| *k == key)
            .expect("only the seven knobs are overridden here");
        vars.push((key, value));
    }
    vars
}

/// Run the binary with `vars` and assert that it refuses its boot naming `key`.
fn assert_refused_naming(vars: &[(&str, &str)], key: &str, case: &str) {
    let (status, output) = run_to_exit(vars);
    assert_eq!(
        status.code(),
        Some(1),
        "{case}: the boot must refuse with exit 1 ({}); output:\n{output}",
        describe(Some(status))
    );
    let refusal = output
        .lines()
        .find(|l| l.starts_with("Error: "))
        .unwrap_or_else(|| panic!("{case}: no `Error:` line; output:\n{output}"));
    assert!(
        refusal.contains(key),
        "{case}: the refusal must name {key}; got: {refusal}"
    );
}

#[test]
fn every_knob_unset_refuses_the_boot_naming_it() {
    for key in KNOBS {
        assert_refused_naming(&env_with(key, None), key, &format!("{key} unset"));
    }
}

#[test]
fn every_knob_empty_refuses_the_boot_naming_it() {
    for key in KNOBS {
        assert_refused_naming(&env_with(key, Some("")), key, &format!("{key} empty"));
    }
}

/// The plan's own examples (H1, criterion 1), and the other edge of each range.
#[test]
fn every_knob_outside_its_range_refuses_the_boot_naming_it() {
    let cases: [(&str, &'static str); 17] = [
        ("MEMORY_PORT", "0"),
        ("MEMORY_PORT", "65536"),
        ("MEMORY_PORT", "port"),
        ("MEMORY_REQUEST_TIMEOUT_SECONDS", "13"),
        ("MEMORY_REQUEST_TIMEOUT_SECONDS", "60"),
        ("DECAY_FACTOR", "0"),
        ("DECAY_FACTOR", "1"),
        ("DECAY_FACTOR", "NaN"),
        ("DECAY_FACTOR", "inf"),
        ("SCHEDULE_HOUR_UTC", "24"),
        ("SCHEDULE_HOUR_UTC", "-1"),
        ("BATCH_SIZE", "0"),
        ("BATCH_SIZE", "1001"),
        ("LEASE_SECONDS", "29"),
        ("LEASE_SECONDS", "3601"),
        ("LEASE_SECONDS", "1.5"),
        ("MEMORY_HOST", "   "),
    ];
    for (key, value) in cases {
        assert_refused_naming(
            &env_with(key, Some(value)),
            key,
            &format!("{key}={value:?}"),
        );
    }
}

/// Stage H3: `HEAT_DB_ENABLED` has no default (ADR-0845), and with "1" each
/// heat-db knob is required. Each refusal names the variable, before anything
/// listens.
#[test]
fn the_heat_db_switch_and_its_knobs_refuse_the_boot_naming_them() {
    let without = |key: &str| -> Vec<(&'static str, &'static str)> {
        cleartext_env()
            .into_iter()
            .filter(|(k, _)| *k != key)
            .collect()
    };
    let mut cases: Vec<(Vec<(&'static str, &'static str)>, &str)> = vec![
        (without("HEAT_DB_ENABLED"), "HEAT_DB_ENABLED"),
        (
            [without("HEAT_DB_ENABLED"), vec![("HEAT_DB_ENABLED", "yes")]].concat(),
            "HEAT_DB_ENABLED",
        ),
    ];
    let on = [
        ("HEAT_DB_ENABLED", "1"),
        ("HEAT_DB_HOST", "127.0.0.1"),
        ("HEAT_DB_PORT", "50051"),
        ("HEAT_DB_HOLDER", "heat-0"),
        ("HEAT_DB_REQUEST_TIMEOUT_SECONDS", "14"),
        ("HEAT_DB_TLS_ENABLED", "0"),
    ];
    for (missing, _) in on.iter().skip(1) {
        let vars: Vec<_> = without("HEAT_DB_ENABLED")
            .into_iter()
            .chain(on.iter().copied().filter(|(k, _)| k != missing))
            .collect();
        cases.push((vars, missing));
    }
    for (vars, key) in cases {
        assert_refused_naming(&vars, key, &format!("{key} missing or invalid"));
    }
}

/// A lookup over the cleartext environment, with one key replaced.
fn lookup_with(key: &str, value: &str) -> impl Fn(&str) -> Option<String> {
    let mut vars: Vec<(String, String)> = cleartext_env()
        .into_iter()
        .filter(|(k, _)| *k != key)
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    vars.push((key.to_string(), value.to_string()));
    move |k| vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())
}

/// Each range edge, inside and outside, through the reader `main` calls.
#[test]
fn the_range_edges_are_the_knobs_table() {
    let inside = [
        ("MEMORY_PORT", "1"),
        ("MEMORY_PORT", "65535"),
        ("DECAY_FACTOR", "0.000001"),
        ("DECAY_FACTOR", "0.999999"),
        ("SCHEDULE_HOUR_UTC", "0"),
        ("SCHEDULE_HOUR_UTC", "23"),
        ("BATCH_SIZE", "1"),
        ("BATCH_SIZE", "1000"),
        ("LEASE_SECONDS", "30"),
        ("LEASE_SECONDS", "3600"),
    ];
    for (key, value) in inside {
        knobs::from_lookup(lookup_with(key, value))
            .unwrap_or_else(|e| panic!("{key}={value} is inside the range; refused: {e}"));
    }
    let outside = [
        ("MEMORY_PORT", "65536"),
        ("DECAY_FACTOR", "-0.5"),
        ("DECAY_FACTOR", "1.0"),
        ("SCHEDULE_HOUR_UTC", "24"),
        ("BATCH_SIZE", "1001"),
        ("LEASE_SECONDS", "29"),
    ];
    for (key, value) in outside {
        let err = knobs::from_lookup(lookup_with(key, value))
            .expect_err(&format!("{key}={value} is outside the range"))
            .to_string();
        assert!(err.contains(key), "the refusal must name {key}; got: {err}");
    }
}

/// The values are USED, not only checked: a reader with a default behind it
/// passes every refusal above and fails here.
#[test]
fn a_set_value_is_returned_verbatim() {
    let got: Knobs = knobs::from_lookup(|k| {
        Some(
            match k {
                "MEMORY_HOST" => "memory.yadgar.svc",
                "MEMORY_PORT" => "50077",
                "DECAY_FACTOR" => "0.5",
                "SCHEDULE_HOUR_UTC" => "7",
                "BATCH_SIZE" => "42",
                "LEASE_SECONDS" => "300",
                _ => return None,
            }
            .to_string(),
        )
    })
    .expect("every knob is set inside its range");
    assert_eq!(got.memory_host(), "memory.yadgar.svc");
    assert_eq!(got.memory_port(), 50077);
    assert_eq!(got.decay_factor(), 0.5);
    assert_eq!(got.schedule_hour_utc(), 7);
    assert_eq!(got.batch_size(), 42);
    assert_eq!(got.lease_ttl(), std::time::Duration::from_secs(300));
}

/// H1 criterion 4: heat owns no `-db`. `Cargo.lock` holds the whole resolved
/// graph, every target and feature included, so it is a stricter check than
/// `cargo tree` for the default target.
#[test]
fn heat_owns_no_store_client() {
    let lock = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.lock"))
        .expect("Cargo.lock is readable");
    for name in ["yadgar-store", "sqlx"] {
        let found = lock
            .lines()
            .filter_map(|l| l.strip_prefix("name = \""))
            .filter_map(|l| l.strip_suffix('"'))
            .any(|n| n == name || n.starts_with(&format!("{name}-")));
        assert!(!found, "Cargo.lock must hold no {name} crate");
    }
}

/// H1 criterion 5: SIGTERM drains and exits 0. No chart sets a grace period
/// yet (H4), so the bound is the drain budget, which sits below any
/// `terminationGracePeriodSeconds` the chart will set.
#[test]
fn sigterm_exits_zero_within_the_drain_budget() {
    let mut booted = Booted::start(&cleartext_env());
    booted.wait_until_listening();

    booted.terminate();
    let started = std::time::Instant::now();
    let status = booted.wait_for_exit("after SIGTERM", DRAIN_BUDGET + MARGIN);

    assert_eq!(
        status.code(),
        Some(0),
        "SIGTERM must drain and exit 0 ({})",
        describe(Some(status))
    );
    assert_eq!(status.signal(), None);
    assert!(
        started.elapsed() <= DRAIN_BUDGET,
        "the exit took {:?}, beyond the drain budget {DRAIN_BUDGET:?}",
        started.elapsed()
    );
}

/// yaadgaar #1486 (ADR-0591): the rotation schedule's refusal keeps its cause
/// out of `Display` (it is the `source`), so the binary must walk the chain. A
/// poll interval of `60s` is refused naming the knob AND the parse reason,
/// which prints exactly once.
#[test]
fn an_unparsable_rotation_interval_prints_its_parse_reason_once() {
    let (status, stderr) = run_to_exit_with_document(
        &cleartext_env(),
        "tlsRotation:\n  pollSeconds: 60s\n  splayMaxSeconds: 300\n",
    );
    assert!(
        !status.success(),
        "a refused boot must exit non-zero: {stderr}"
    );
    assert!(
        stderr.contains("pollSeconds"),
        "the knob is not named: {stderr}"
    );
    assert_eq!(
        stderr.matches("invalid digit found in string").count(),
        1,
        "the parse reason must print exactly once: {stderr}"
    );
}

/// THE EXIT OF A BOOT MUST NOT WAIT ON THE HOST'S DISK (yaadgaar 1556, found in
/// recall by 1549). The overlay the rig mounts over `/etc` is flushed to its
/// upper layer's filesystem when the namespace dies, unless it is `volatile`.
/// On a busy CI runner that flush outlasted `BOOT_DEADLINE` and refusing boots
/// failed after printing their `Error: ` line. The flush has no deterministic
/// trigger here, so this holds the mount option that removes it.
#[test]
fn the_rigs_overlay_is_volatile_so_its_teardown_does_not_flush_the_host_disk() {
    let table = mountinfo();
    // The host may itself be an overlay (a container runner): take the mount
    // on `/etc`, the fifth field, which is the rig's.
    let line = table
        .lines()
        .rfind(|l| l.split(' ').nth(4) == Some("/etc") && l.contains(" - overlay overlay "))
        .unwrap_or_else(|| panic!("no overlay mount on /etc in:\n{table}"));
    // Older kernels show the flag as `volatile`, newer ones as `fsync=volatile`.
    let super_options = line.rsplit(" - overlay overlay ").next().unwrap();
    assert!(
        super_options
            .split(',')
            .any(|o| o == "volatile" || o == "fsync=volatile"),
        "the overlay must be mounted `volatile`: {super_options}"
    );
}
