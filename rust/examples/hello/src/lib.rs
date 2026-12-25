// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors

//! An example plugin in Rust: a native, a callback into the script, and work done on a
//! thread of its own whose result comes back on the script thread.

use hoxorion_sdk::prelude::*;

struct Hello {
    greeted: u32,
}

impl Plugin for Hello {
    fn new() -> Self {
        Hello { greeted: 0 }
    }

    fn on_load(&mut self) {
        log::info("hello loaded");
    }

    fn on_player_connect(&mut self, player: i32) {
        log::info(&format!("player {player} joined"));
    }
}

/// Writes "Hello, <name>!" into `out`; returns the length of `name`.
#[native("Hello_Greet")]
fn greet(name: AmxStr, out: AmxBuf) -> usize {
    out.write(&format!("Hello, {name}!"));
    Hello::with(|hello| hello.greeted += 1); // the plugin's state, from a native
    name.chars().count()
}

/// Doubles `value` on a thread of its own, then calls `OnHelloDone` from the script thread.
#[native("Hello_Slow")]
fn slow(amx: &Amx, value: Cell) -> bool {
    let Some(script) = amx.id() else { return false };
    std::thread::spawn(move || {
        let result = value * 2; // the slow part: a query, a request, a file
        scripts::post(move || {
            scripts::with(script, |amx| {
                let _ = hello_done(amx, result);
            });
        });
    });
    true
}

/// How many greetings so far.
#[native("Hello_Greeted")]
fn greeted() -> u32 {
    Hello::with(|hello| hello.greeted).unwrap_or(0)
}

/// The slow work of `Hello_Slow` finished, with its result.
#[callback("OnHelloDone")]
fn hello_done(value: i64) {}

hoxorion_plugin! {
    plugin: Hello,
    natives: [greet, slow, greeted],
    callbacks: [hello_done],
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoxorion_sdk::testing::{Received, Server};

    /// The include kept beside the plugin says what the plugin does.
    #[test]
    fn the_include_matches_the_plugin() {
        let text = std::fs::read_to_string("hello.inc").unwrap();
        let found = hoxorion_sdk::include::compare(&text, HOXORION_NATIVES, HOXORION_CALLBACKS);
        assert!(found.is_empty(), "{found:#?}");
    }

    #[test]
    fn greets_into_the_buffer() {
        let server = Server::start();
        assert!(server.load(hoxorion_plugin_load));
        assert!(server.logged("hello loaded"));
        let script = server.script(32);
        script.load(hoxorion_plugin_amx_load);
        let (name, out) = (script.string("World"), script.buffer(32));
        assert_eq!(script.call("Hello_Greet", &[name, out, 32]), Some(5));
        assert_eq!(script.read_string(out), "Hello, World!");
        assert!(script.call("Hello_Greeted", &[]).unwrap() >= 1);
    }

    #[test]
    fn another_thread_reaches_the_state_on_the_script_thread() {
        let server = Server::start();
        assert!(server.load(hoxorion_plugin_load));
        let script = server.script(32);
        script.load(hoxorion_plugin_amx_load);
        let before = script.call("Hello_Greeted", &[]).unwrap();
        std::thread::spawn(|| assert!(Hello::post_with(|hello| hello.greeted += 10)))
            .join()
            .unwrap();
        assert_eq!(script.call("Hello_Greeted", &[]), Some(before)); // not before the tick
        assert_eq!(server.tick(), 1);
        assert_eq!(script.call("Hello_Greeted", &[]), Some(before + 10));
    }

    #[test]
    fn a_missing_argument_is_logged_with_the_line() {
        let server = Server::start();
        assert!(server.load(hoxorion_plugin_load));
        let script = server.script(32);
        script.load(hoxorion_plugin_amx_load);
        script.set_caller("in native Hello_Greet, called at gm.pwn:12");
        assert_eq!(script.call("Hello_Greet", &[]), Some(0));
        assert!(server.logged("gm.pwn:12"));
    }

    #[test]
    fn the_slow_result_comes_back_to_the_script() {
        let server = Server::start();
        assert!(server.load(hoxorion_plugin_load));
        let script = server.script(64);
        script.load(hoxorion_plugin_amx_load);
        script.answer("OnHelloDone", |_| 1);
        assert_eq!(script.call("Hello_Slow", &[21]), Some(1));
        let give_up = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while script.calls("OnHelloDone").is_empty() && std::time::Instant::now() < give_up {
            server.tick();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(script.calls("OnHelloDone"), vec![vec![Received::Int(42)]]);
    }
}
