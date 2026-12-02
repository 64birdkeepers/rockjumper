// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A host that changes `TZ` has the engine read it again, as node does when `process.env.TZ` is set.
//!
//! The one test in its own binary, since it changes the process's environment.
#![expect(
    unsafe_code,
    reason = "setting `TZ` is unsafe, the test being alone makes it sound"
)]

use rockjumper::{Api as _, Engine};

fn local_text(engine: &mut Engine) -> String {
    let value = engine
        .eval("new Date('2018-04-14T12:34:56.789Z').toString()")
        .expect("a date");
    engine.to_rust_string(value).expect("a string")
}

#[test]
fn a_changed_tz_is_read_again() {
    let mut engine = Engine::new();
    for (zone, offset) in [("Europe/London", "GMT+0100"), (":Asia/Tokyo", "GMT+0900")] {
        // SAFETY: this binary holds this test alone, so no other thread reads the environment.
        unsafe { std::env::set_var("TZ", zone) };
        engine.reread_time_zone();
        let text = local_text(&mut engine);
        assert!(text.contains(offset), "{zone}: {text}");
    }
    // SAFETY: as above.
    unsafe { std::env::remove_var("TZ") };
    engine.reread_time_zone();
    let text = local_text(&mut engine);
    assert!(
        text.starts_with("Sat Apr 14 2018"),
        "the machine's zone: {text}"
    );
}
