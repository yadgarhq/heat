//! heat's own knobs: the plan's Knobs table (`plans/the-background-modules.md`,
//! "Knobs", heat rows; P12 classifies them).
//!
//! **NO COMPILED-IN DEFAULT (ADR-0569).** Each knob is read from its one
//! source, the environment the chart renders. An unset, empty, unparsable or
//! out-of-range value refuses the boot, and the refusal names the variable and
//! the chart value an operator edits. The defaults the table names live in the
//! chart's `values.yaml` (H4), never here. `DECAY_FACTOR` has no chart default
//! at all (OR7 (a)): the estate sets 0.988.
//!
//! `MEMORY_REQUEST_TIMEOUT_SECONDS` is the seventh knob of the table. It is
//! read by [`crate::upstream::request_timeout_from_lookup`], through
//! `yadgar_dial`'s own bound of 14 to 59 seconds, as every module that dials
//! reads it.
//!
//! The ranges, as the table states them:
//!
//! | Env                 | Chart value        | Range                        |
//! | ------------------- | ------------------ | ---------------------------- |
//! | `MEMORY_HOST`       | `memory.host`      | a non-blank string           |
//! | `MEMORY_PORT`       | `memory.port`      | integer 1-65535              |
//! | `DECAY_FACTOR`      | `decay.factor`     | number, above 0 and below 1  |
//! | `SCHEDULE_HOUR_UTC` | `schedule.hourUtc` | integer 0-23                 |
//! | `BATCH_SIZE`        | `batch.size`       | integer 1-1000               |
//! | `LEASE_SECONDS`     | `lease.ttlSeconds` | integer 30-3600              |
//!
//! H1 reads and checks them. The pass (H2) and the lease (H3) use them.

use std::time::Duration;

/// A knob that cannot be used, named with its chart value.
#[derive(Debug, thiserror::Error)]
pub enum KnobError {
    /// The variable is absent.
    #[error(
        "{env} is NOT SET. It has no compiled-in default (ADR-0569): heat reads it from \
         the environment alone and refuses to start rather than invent a value. The chart \
         renders it from `{chart}`."
    )]
    Unset {
        /// The environment variable.
        env: &'static str,
        /// The chart value that renders it.
        chart: &'static str,
    },

    /// The variable is set to nothing, or to blanks only.
    #[error(
        "{env} is set but EMPTY. It has no compiled-in default (ADR-0569), so there is \
         nothing to fall back to. The chart renders it from `{chart}`; a values override \
         that nulls it produces exactly this."
    )]
    Empty {
        /// The environment variable.
        env: &'static str,
        /// The chart value that renders it.
        chart: &'static str,
    },

    /// The value does not parse, or is outside its range.
    #[error("{env} is {value:?}, and it must be {range}. The chart renders it from `{chart}`.")]
    OutOfRange {
        /// The environment variable.
        env: &'static str,
        /// The chart value that renders it.
        chart: &'static str,
        /// The value as it was read.
        value: String,
        /// The range the Knobs table gives, in words.
        range: &'static str,
    },
}

/// heat's knobs, each read and checked.
#[derive(Clone, Debug, PartialEq)]
pub struct Knobs {
    memory_host: String,
    memory_port: u16,
    decay_factor: f64,
    schedule_hour_utc: u8,
    batch_size: u32,
    lease_ttl: Duration,
}

impl Knobs {
    /// The name `memory` is dialled at: its headless Service (D23).
    pub fn memory_host(&self) -> &str {
        &self.memory_host
    }

    /// The port `memory` serves on.
    pub fn memory_port(&self) -> u16 {
        self.memory_port
    }

    /// The factor one nightly pass multiplies heat by (`AdjustHeat`'s `decay`).
    pub fn decay_factor(&self) -> f64 {
        self.decay_factor
    }

    /// The UTC hour from which the nightly pass may start.
    pub fn schedule_hour_utc(&self) -> u8 {
        self.schedule_hour_utc
    }

    /// The ids one enumeration page holds: the pass's bounded batch.
    pub fn batch_size(&self) -> u32 {
        self.batch_size
    }

    /// The time to live of the single-runner lease.
    pub fn lease_ttl(&self) -> Duration {
        self.lease_ttl
    }
}

/// Read the knobs from the process environment.
pub fn from_env() -> Result<Knobs, KnobError> {
    from_lookup(|key| std::env::var(key).ok())
}

/// The same decision, over an injected lookup.
///
/// **A seam, because environment variables are process-global.** A test that
/// sets one steers every other test running in the same binary.
pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Knobs, KnobError> {
    let read = |env: &'static str, chart: &'static str| -> Result<String, KnobError> {
        match lookup(env) {
            None => Err(KnobError::Unset { env, chart }),
            Some(v) if v.trim().is_empty() => Err(KnobError::Empty { env, chart }),
            Some(v) => Ok(v.trim().to_string()),
        }
    };
    let integer = |env: &'static str,
                   chart: &'static str,
                   min: u64,
                   max: u64,
                   range: &'static str|
     -> Result<u64, KnobError> {
        let value = read(env, chart)?;
        match value.parse::<u64>() {
            Ok(n) if (min..=max).contains(&n) => Ok(n),
            _ => Err(KnobError::OutOfRange {
                env,
                chart,
                value,
                range,
            }),
        }
    };

    let memory_host = read("MEMORY_HOST", "memory.host")?;
    let memory_port = integer(
        "MEMORY_PORT",
        "memory.port",
        1,
        65535,
        "an integer from 1 to 65535",
    )?;
    let decay_factor = {
        let (env, chart) = ("DECAY_FACTOR", "decay.factor");
        let value = read(env, chart)?;
        match value.parse::<f64>() {
            // `f64::from_str` accepts "NaN" and "inf"; neither is in (0, 1).
            Ok(f) if f.is_finite() && f > 0.0 && f < 1.0 => f,
            _ => {
                return Err(KnobError::OutOfRange {
                    env,
                    chart,
                    value,
                    range: "a number above 0 and below 1 (the estate sets 0.988)",
                })
            }
        }
    };
    let schedule_hour_utc = integer(
        "SCHEDULE_HOUR_UTC",
        "schedule.hourUtc",
        0,
        23,
        "an integer from 0 to 23",
    )?;
    let batch_size = integer(
        "BATCH_SIZE",
        "batch.size",
        1,
        1000,
        "an integer from 1 to 1000",
    )?;
    let lease_seconds = integer(
        "LEASE_SECONDS",
        "lease.ttlSeconds",
        30,
        3600,
        "an integer from 30 to 3600",
    )?;

    // The ranges above bound every value below its target type.
    Ok(Knobs {
        memory_host,
        memory_port: u16::try_from(memory_port).expect("1..=65535 fits u16"),
        decay_factor,
        schedule_hour_utc: u8::try_from(schedule_hour_utc).expect("0..=23 fits u8"),
        batch_size: u32::try_from(batch_size).expect("1..=1000 fits u32"),
        lease_ttl: Duration::from_secs(lease_seconds),
    })
}
