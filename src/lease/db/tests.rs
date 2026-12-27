//! The heat-db knobs (stage H3): the switch, the required knobs behind it,
//! and that no refusal prints the holder name (#1247).

use super::*;

const NAME: &str = "heat-7f9c4d-abcde";

fn on() -> Vec<(&'static str, String)> {
    vec![
        (ENABLED, "1".into()),
        (HOST, "heat-db".into()),
        (PORT, "50051".into()),
        (HOLDER, NAME.into()),
        (REQUEST_TIMEOUT, "14".into()),
        ("HEAT_DB_TLS_ENABLED", "0".into()),
    ]
}

fn with<'v>(vars: &'v [(&'static str, String)]) -> impl Fn(&str) -> Option<String> + 'v {
    move |key| vars.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone())
}

fn set(
    mut vars: Vec<(&'static str, String)>,
    key: &'static str,
    value: &str,
) -> Vec<(&'static str, String)> {
    vars.retain(|(k, _)| *k != key);
    vars.push((key, value.into()));
    vars
}

fn unset(mut vars: Vec<(&'static str, String)>, key: &str) -> Vec<(&'static str, String)> {
    vars.retain(|(k, _)| *k != key);
    vars
}

#[test]
fn zero_reads_no_other_heat_db_knob() {
    let vars = vec![(ENABLED, "0".to_string())];
    assert_eq!(from_lookup(with(&vars)).unwrap(), Configured::Off);
}

#[test]
fn one_reads_every_knob() {
    let vars = on();
    let Configured::On(s) = from_lookup(with(&vars)).unwrap() else {
        panic!("\"1\" configures heat-db");
    };
    assert_eq!(s.host, "heat-db");
    assert_eq!(s.port, 50051);
    assert_eq!(s.request_timeout, Duration::from_secs(14));
    assert_eq!(s.tls, None);
}

#[test]
fn the_switch_has_no_default() {
    for vars in [
        unset(on(), ENABLED),
        set(on(), ENABLED, ""),
        set(on(), ENABLED, "yes"),
    ] {
        let message = from_lookup(with(&vars)).unwrap_err().to_string();
        assert!(message.contains(ENABLED), "got: {message}");
        assert!(message.contains("heatDb.enabled"), "got: {message}");
    }
}

#[test]
fn each_required_knob_refuses_naming_it() {
    for key in [HOST, PORT, HOLDER, REQUEST_TIMEOUT, "HEAT_DB_TLS_ENABLED"] {
        let vars = unset(on(), key);
        let message = from_lookup(with(&vars)).unwrap_err().to_string();
        assert!(message.contains(key), "{key}: got {message}");
    }
    for (key, bad) in [(PORT, "0"), (PORT, "65536"), (REQUEST_TIMEOUT, "5")] {
        let vars = set(on(), key, bad);
        let message = from_lookup(with(&vars)).unwrap_err().to_string();
        assert!(message.contains(key), "{key}={bad}: got {message}");
    }
}

#[test]
fn a_holder_over_128_bytes_refuses_without_printing_it() {
    let long = "h".repeat(129);
    let vars = set(on(), HOLDER, &long);
    let error = from_lookup(with(&vars)).unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains(HOLDER) && message.contains("129"),
        "got: {message}"
    );
    assert!(
        !message.contains(&long),
        "the holder name is never printed (#1247)"
    );
    let vars = set(on(), HOLDER, &"h".repeat(128));
    assert!(from_lookup(with(&vars)).is_ok(), "128 bytes is the edge");
}

#[test]
fn the_tls_refusal_names_the_heat_db_chart_block() {
    let vars = set(on(), "HEAT_DB_TLS_ENABLED", "maybe");
    let message = from_lookup(with(&vars)).unwrap_err().to_string();
    assert!(message.contains("HEAT_DB_TLS_ENABLED"), "got: {message}");
    assert!(message.contains("heatDb.tls.enabled"), "got: {message}");
}

#[test]
fn neither_settings_nor_a_lease_error_shows_the_holder() {
    let vars = on();
    let configured = from_lookup(with(&vars)).unwrap();
    assert!(!format!("{configured:?}").contains(NAME));
    let status = Status::new(Code::Internal, format!("holder {NAME} refused"));
    let shown = store_error(&status).to_string();
    assert!(!shown.contains(NAME), "got: {shown}");
    assert!(shown.contains("Internal"), "the code alone: {shown}");
}

#[test]
fn failed_precondition_is_not_held_and_other_codes_are_errors() {
    assert!(granted(Ok(())).unwrap());
    assert!(!granted::<()>(Err(Status::failed_precondition("x"))).unwrap());
    for code in [
        Code::Unavailable,
        Code::PermissionDenied,
        Code::InvalidArgument,
    ] {
        assert!(
            granted::<()>(Err(Status::new(code, "x"))).is_err(),
            "{code:?}"
        );
    }
}
