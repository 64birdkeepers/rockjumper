// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The shell's debugger, which waits only under JavaScript Promise Integration.

use rockjumper::Engine;
use rockjumper::host::{Pause, Resume};

use crate::abi::{self, Wait};
use crate::command::Command;
use crate::json::{self, Object};
use crate::remote::Chain;
use crate::{remote, shell};

#[expect(
    clippy::needless_pass_by_value,
    reason = "the engine's `OnPause` hands the pause over"
)]
pub(crate) fn on_pause(engine: &mut Engine, pause: Pause) -> Resume {
    let mut event = Object::new().text("event", "paused");
    event = match pause {
        Pause::Breakpoint(_) => event.text("reason", "breakpoint"),
        Pause::Statement => event.text("reason", "debugger"),
        Pause::Thrown { error, caught, .. } => event
            .text("reason", if caught { "caught" } else { "exception" })
            .raw("value", &remote::describe(engine, error)),
        Pause::Step | _ => event.text("reason", "step"),
    };
    let frames = frames(engine);
    let scopes = frame_scopes(engine, 0);
    abi::send(&event.raw("frames", &frames).raw("scopes", &scopes).finish());

    let resume = wait_for_resume(engine);
    abi::send(&Object::new().text("event", "resumed").finish());
    resume
}

fn wait_for_resume(engine: &mut Engine) -> Resume {
    loop {
        let Some(command) = Command::next(Wait::Yes) else {
            return Resume::Continue;
        };
        let id = command.number(1);
        match command.name() {
            "resume" => return Resume::Continue,
            "step-over" => return Resume::StepOver,
            "step-into" => return Resume::StepInto,
            "step-out" => return Resume::StepOut,
            "stop" => {
                engine.terminate();
                return Resume::Continue;
            }
            "eval" => evaluate_in_frame(engine, id, command.number(3) as usize, command.text(2)),
            "scopes" => {
                let depth = command.number(2) as usize;
                let scopes = frame_scopes(engine, depth);
                let event = Object::new()
                    .text("event", "scopes")
                    .number("depth", depth as f64)
                    .raw("scopes", &scopes);
                abi::send(&event.finish());
            }
            // The listing compiles in an engine of its own.
            "properties" | "complete" | "breakpoints" | "exceptions" | "release" | "bytecode" => {
                shell::answer(engine, &command);
            }
            // These would run code amid the paused program.
            "run" | "preview" => {
                let event = Object::new()
                    .text("event", "busy")
                    .number("id", f64::from(id));
                abi::send(&event.finish());
            }
            _ => {}
        }
    }
}

/// Runs a console line in the chosen paused frame, as a direct `eval` there.
fn evaluate_in_frame(engine: &mut Engine, id: u32, depth: usize, source: &str) {
    let event = match engine.eval_in_frame_at(depth, source) {
        Ok(value) => Object::new()
            .text("event", "result")
            .raw("value", &remote::describe(engine, value)),
        Err(error) => Object::new()
            .text("event", "exception")
            .raw("value", &remote::describe(engine, error)),
    };
    abi::send(&event.number("id", f64::from(id)).finish());
}

fn frame_scopes(engine: &mut Engine, depth: usize) -> String {
    let views = engine.frame_scopes(depth);
    remote::scopes(engine, views, Chain::Frame)
}

fn frames(engine: &mut Engine) -> String {
    let frames = engine.call_frames().into_iter().map(|frame| {
        let mut out = Object::new().text("name", &frame.name);
        if let Some(at) = frame.at {
            out = out
                .text("file", &at.file)
                .number("line", f64::from(at.line))
                .number("column", f64::from(at.column));
        }
        out.finish()
    });
    json::array(frames)
}
