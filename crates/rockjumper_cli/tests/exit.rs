// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A shell that exits while its helper threads still allocate ends quietly.

use std::process::{Command, Stdio};

/// Views made and written by compiled code until the end, which keeps the helpers busy at exit.
const PROGRAM: &str = r"
(function(){
  const out = [];
  const make = (kind) => new Function('view', 'value', 'count',
    'let wrote = 0; for (let i = 0; i < count; i++) { view[i] = value; ' +
    'if (view[i] === value) wrote++; } return wrote;');
  const measure = () => new Function('view', 'count',
    'let s = 0; for (let i = 0; i < count; i++) s += view[i] === undefined ? 1000 : view[i]; ' +
    'return s + view.length * 100000;');
  const fill8 = make(), fill16 = make(), fill32 = make(), fill64 = make();
  const sum8 = measure(), sum16 = measure(), sum32 = measure(), sum64 = measure();
  const scratch = new ArrayBuffer(256);
  for (let r = 0; r < 3000; r++) {
    fill8(new Uint8Array(scratch, 8, 16), r & 127, 16);
    sum8(new Uint8Array(scratch, 8, 16), 17);
    fill16(new Uint16Array(scratch, 8, 8), r, 8);
    sum16(new Uint16Array(scratch, 8, 8), 9);
    fill32(new Int32Array(scratch, 16, 8), r, 8);
    sum32(new Int32Array(scratch, 16, 8), 9);
    fill64(new Float64Array(scratch, 64, 8), r / 2, 8);
    sum64(new Float64Array(scratch, 64, 8), 9);
  }

  const pool = new ArrayBuffer(4096);
  let made = 0;
  for (let i = 0; i < 20000; i++) {
    const slice = new Uint16Array(pool, (i & 511) * 8, 4);
    slice[i & 3] = i;
    made += slice[i & 3] + slice.length + (slice[4] === undefined ? 1 : 0);
  }
  out.push(made);
})();
";

#[test]
fn an_exit_while_helpers_allocate_ends_quietly() {
    let children: Vec<_> = (0..16)
        .map(|_| {
            Command::new(env!("CARGO_BIN_EXE_rockjumper"))
                .args(["-e", PROGRAM])
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .expect("the shell runs")
        })
        .collect();
    for child in children {
        let output = child.wait_with_output().expect("its output");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            "",
            "nothing on standard error"
        );
        assert_eq!(output.status.code(), Some(0));
    }
}
