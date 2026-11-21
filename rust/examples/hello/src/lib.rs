// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors

//! An example plugin in Rust: a native, a callback into the script, and work done on a
//! thread of its own whose result comes back on the script thread.

use hoxorion_sdk::prelude::*;

struct Hello;

impl Plugin for Hello {
    fn new() -> Self {
        Hello
    }

    fn on_load(&mut self) {
        log::info("hello loaded");
    }

    fn on_player_connect(&mut self, player: i32) {
        log::info(&format!("player {player} joined"));
    }
}

/// `native Hello_Greet(const name[], out[], size = sizeof(out));`
fn greet(_amx: &Amx, name: AmxStr, out: AmxBuf) -> Cell {
    out.write(&format!("Hello, {name}!"));
    name.chars().count() as Cell
}

/// `native Hello_Slow(value);` — doubles `value` on a thread of its own, then calls the
/// script's `OnHelloDone(value)` from the script thread.
fn slow(amx: &Amx, value: Cell) -> Cell {
    let Some(script) = amx.id() else { return 0 };
    std::thread::spawn(move || {
        let result = value * 2; // the slow part: a query, a request, a file
        scripts::post(move || {
            scripts::with(script, |amx| {
                let _ = amx.call_public("OnHelloDone", &mut [Value::Int(result)]);
            });
        });
    });
    1
}

hoxorion_plugin! {
    plugin: Hello,
    natives: [
        "Hello_Greet" => greet(AmxStr, AmxBuf),
        "Hello_Slow"  => slow(Cell),
    ],
}
