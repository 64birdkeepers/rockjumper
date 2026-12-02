// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The `%`-named functions a measuring host calls.
//!
//! Under `--allow-natives-syntax`, the runtime call stats (`%GetAndResetRuntimeCallStats`) and what
//! tier a function runs in. Installed in every realm once the flag is given
//! (`Config::with_js_flags`), in every build.

use std::time::Duration;

use crate::{Api, Engine, Value};

impl Engine {
    /// Turns natives syntax on or off for what is compiled from now on, as V8's flag set at run
    /// time does, each live realm given the `%` functions it lacks when it turns on.
    pub fn switch_natives(&mut self, on: bool) {
        rockjumper_syntax::allow_natives(on);
        if !on {
            return;
        }
        for index in 0..self.realms.len() {
            if !self.realm_is_alive(index) {
                continue;
            }
            self.in_realm(index, |engine| {
                let global = engine.global_object();
                let key = engine.key("%GetUndetectable");
                if Api::ordinary_own_property(engine, global, key).is_none() {
                    install(engine);
                }
            });
        }
    }
}

/// Defines the measuring functions on the running realm's global object.
pub fn install(engine: &mut Engine) {
    engine.host_function("%GetAndResetRuntimeCallStats", 0, |engine, _, _| {
        let table = engine.runtime_call_stats(true);
        Ok(engine.string_value(&table))
    });
    engine.host_function("%OptimizeFunctionOnNextCall", 1, |engine, _, args| {
        engine.optimize_function_on_next_call(args.first().copied().unwrap_or(Value::UNDEFINED));
        Ok(Value::UNDEFINED)
    });
    engine.host_function("%OptimizeMaglevOnNextCall", 1, |engine, _, args| {
        engine.optimize_maglev_on_next_call(args.first().copied().unwrap_or(Value::UNDEFINED));
        Ok(Value::UNDEFINED)
    });
    // Feedback is made as a body runs, and nothing needs to be prepared for a compile here.
    engine.host_function("%PrepareFunctionForOptimization", 1, |_, _, _| {
        Ok(Value::UNDEFINED)
    });
    engine.host_function("%GetOptimizationStatus", 1, |engine, _, args| {
        let status = engine.optimization_status(args.first().copied().unwrap_or(Value::UNDEFINED));
        Ok(i32::try_from(status).map_or_else(|_| Value::number(f64::from(status)), Value::int))
    });
    engine.host_function("%DeoptimizeFunction", 1, |engine, _, args| {
        engine.deoptimize_function(args.first().copied().unwrap_or(Value::UNDEFINED));
        Ok(Value::UNDEFINED)
    });
    engine.host_function("%NeverOptimizeFunction", 1, |engine, _, args| {
        engine.never_optimize_function(args.first().copied().unwrap_or(Value::UNDEFINED));
        Ok(Value::UNDEFINED)
    });
    engine.host_function("%IsBeingInterpreted", 0, |engine, _, _| {
        Ok(Value::from(!engine.running_compiled_code()))
    });
    // A fresh object with `[[IsHTMLDDA]]`, as V8's for its tests, `typeof` calling it undefined.
    engine.host_function("%GetUndetectable", 0, |engine, _, _| {
        let object = engine.new_ordinary_object();
        engine.mark_html_dda(object);
        Ok(Value::from_object(object))
    });
}

/// What the runtime call stats count, read at once.
///
/// The compiler's bodies and time, collections and time, and the front end's phases
/// (`rockjumper_syntax::stats`) since the engine's last reset.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CallCounts {
    compiled: u64,
    building: Duration,
    compiling: Duration,
    collections: u64,
    collecting: Duration,
    phases: [(u64, u64); rockjumper_syntax::stats::PHASE_COUNT],
}

impl CallCounts {
    fn now(engine: &Engine) -> Self {
        let jit = engine.jit_counters();
        Self {
            compiled: jit.compiled,
            building: jit.building,
            compiling: jit.compiling,
            collections: engine.collections(),
            collecting: engine.gc_stats().time,
            phases: rockjumper_syntax::stats::PHASES.map(|phase| (phase.count(), phase.nanos())),
        }
    }
}

#[doc(hidden)]
impl Engine {
    /// The runtime call stats as `--runtime-call-stats` tabulates them.
    ///
    /// A row per compiler stage, collector and front end phase, by time and count. `reset` restarts
    /// them, and `--trace-opt-verbose` prints the compiler's report too.
    pub fn runtime_call_stats(&mut self, reset: bool) -> String {
        use std::fmt::Write as _;
        let (now, since) = (CallCounts::now(self), self.call_counts_since);
        let millis = |now: Duration, since: Duration| now.saturating_sub(since).as_secs_f64() * 1e3;
        let mut rows: Vec<(&str, u64, f64)> = vec![
            (
                "Compile_Build",
                now.compiled - since.compiled,
                millis(now.building, since.building),
            ),
            (
                "Compile_Optimize",
                now.compiled - since.compiled,
                millis(now.compiling, since.compiling),
            ),
            (
                "GC_Collect",
                now.collections - since.collections,
                millis(now.collecting, since.collecting),
            ),
        ];
        for ((phase, &(count, nanos)), &(count_since, nanos_since)) in
            rockjumper_syntax::stats::PHASES
                .iter()
                .zip(&now.phases)
                .zip(&since.phases)
        {
            rows.push((
                phase.name,
                count - count_since,
                (nanos - nanos_since) as f64 / 1e6,
            ));
        }
        rows.retain(|row| row.1 > 0);
        rows.sort_by(|a, b| b.2.total_cmp(&a.2));
        // From `+0.0`, an empty `sum` of doubles is `-0.0`, which prints with its sign.
        let total_time = rows
            .iter()
            .map(|row| row.2)
            .fold(0.0, |all, time| all + time);
        let total_count: u64 = rows.iter().map(|row| row.1).sum();
        let share = |part: f64, whole: f64| {
            if whole > 0.0 {
                part / whole * 100.0
            } else {
                0.0
            }
        };
        let mut table = String::new();
        writeln!(
            table,
            "{:<40} {:>14} {:>9} {:>12} {:>9}",
            "Runtime Function/C++ Builtin", "Time", "", "Count", ""
        )
        .expect("a String takes every write");
        writeln!(table, "{}", "=".repeat(88)).expect("a String takes every write");
        for (name, count, time) in &rows {
            writeln!(
                table,
                "{name:<40} {time:>11.2}ms {:>8.2}% {count:>12} {:>8.2}%",
                share(*time, total_time),
                share(*count as f64, total_count as f64)
            )
            .expect("a String takes every write");
        }
        writeln!(table, "{}", "-".repeat(88)).expect("a String takes every write");
        writeln!(
            table,
            "{:<40} {total_time:>11.2}ms {:>8.2}% {total_count:>12} {:>8.2}%",
            "Total", 100.0, 100.0
        )
        .expect("a String takes every write");
        if crate::jit::reporting() {
            self.report_jit();
        }
        if reset {
            self.call_counts_since = now;
        }
        table
    }
}
