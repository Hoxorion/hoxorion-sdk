# hoxorion-sdk

> Write plugins for the Hoxorion server in **Rust, C or C++**: one contract, three languages.

[![CI](https://github.com/Hoxorion/hoxorion-sdk/actions/workflows/ci.yml/badge.svg?branch=master)](https://github.com/Hoxorion/hoxorion-sdk/actions/workflows/ci.yml)
[![Contract](https://github.com/Hoxorion/hoxorion-sdk/actions/workflows/contract.yml/badge.svg?branch=master)](https://github.com/Hoxorion/hoxorion-sdk/actions/workflows/contract.yml)
[![crates.io](https://img.shields.io/crates/v/hoxorion-sdk?label=crates.io)](https://crates.io/crates/hoxorion-sdk)
[![Downloads](https://img.shields.io/crates/d/hoxorion-sdk)](https://crates.io/crates/hoxorion-sdk)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue)](https://github.com/Hoxorion/hoxorion-sdk/blob/master/LICENSE)
[![DCO](https://img.shields.io/badge/DCO-required-blue)](https://github.com/Hoxorion/hoxorion-sdk/blob/master/DCO)
[![CLA](https://img.shields.io/badge/CLA-required-blue)](https://github.com/Hoxorion/hoxorion-sdk/blob/master/CLA.md)
![ABI](https://img.shields.io/badge/plugin%20ABI-1-purple)
![Rust](https://img.shields.io/badge/Rust-2024%20edition-orange)
![C](https://img.shields.io/badge/C-C11-555555)
![C++](https://img.shields.io/badge/C%2B%2B-C%2B%2B17-00599C)
![Platforms](https://img.shields.io/badge/platforms-Linux%20%7C%20Windows%20%7C%20macOS-green)
[![Issues](https://img.shields.io/github/issues/Hoxorion/hoxorion-sdk)](https://github.com/Hoxorion/hoxorion-sdk/issues)
[![Last commit](https://img.shields.io/github/last-commit/Hoxorion/hoxorion-sdk/master)](https://github.com/Hoxorion/hoxorion-sdk/commits/master)

## Overview

A plugin is a shared library (`.so` on Linux, `.dll` on Windows, `.dylib` on macOS) that the
server loads from `plugins/`. It adds natives that scripts call, calls back into scripts,
hears the server's tick, its events and players coming and going, and can do slow work on
threads of its own.

The contract between the server and a plugin is a C table of functions. This repository
holds that contract in three forms, kept identical:

| You write in | You use | You need |
| --- | --- | --- |
| Rust | the [`hoxorion-sdk`](https://crates.io/crates/hoxorion-sdk) crate, in `rust/` | Rust, 2024 edition |
| C | `c/include/hoxorion/plugin.h` | any C11 compiler |
| C++ | `cpp/include/hoxorion/plugin.hpp`, header-only | any C++17 compiler |

The server cannot tell the three apart. Its tests build a plugin in each and load them, so
the headers and the crate cannot drift apart without a test failing.

### Features

| Area | What a plugin gets |
| --- | --- |
| Natives | Typed arguments read off the function's signature; strings, buffers, arrays and references checked by the server at every address. |
| Calling scripts | Any public, with integers, floats, strings, arrays and `&` references written back; any native the script has, checked as the script's own call. |
| Callbacks | Declared once, called typed, and written as a `forward` into the include. |
| Events | The tick, players connecting and leaving, every callback the server raises, and a filter that can stop a player's text, command or dialog response. |
| Threads | A bounded pool of threads of the plugin's own, with keyed lanes that keep order; work handed back to the script thread, and a reply to the script that asked; every task runs exactly once. |
| Timers | Once after a delay or again and again, on the script thread, cancellable. |
| Handles and settings | Numbers a script keeps for values the plugin holds; settings from a `.env` file, the environment winning over it. |
| Logging | The server's log under the plugin's name, from any thread; a file of the plugin's own, rotated by size, written on its own thread; lines that repeat, throttled. |
| Diagnostics | The script file and line that called a native; a per-line debug hook; bug reports to Sentry; per-plugin timings in the server console. |
| Includes | The `.inc` written from the plugin, or one kept by hand checked against it. |
| Safety | Panics and exceptions caught at every entry point; a script handle kept past its call is refused, not followed. |
| Testing | The plugin loaded in `cargo test`, with no server. |

## Installation

**Rust.** The SDK is on [crates.io](https://crates.io/crates/hoxorion-sdk). A plugin is a
`cdylib`:

```sh
cargo new --lib my-plugin && cd my-plugin
cargo add hoxorion-sdk
cargo add hoxorion-sdk --dev --features testing
```

```toml
[lib]
crate-type = ["cdylib"]

[dependencies]
hoxorion-sdk = { version = "0.1", features = ["log"] }

[dev-dependencies]
hoxorion-sdk = { version = "0.1", features = ["testing"] }
```

The export macros come with it (`hoxorion-macros`, re-exported by the prelude): there is
nothing else to add. Optional features:

| Feature | What it adds |
| --- | --- |
| `log` | lines written through the `log` crate go to the server's log |
| `gzip` | rotated copies of the plugin's log file kept as `.gz` |
| `sentry` | panics and error lines sent to a Sentry project |
| `testing` | a stand-in server, to load the plugin in `cargo test` |

`cargo build --release` gives `target/release/libmy_plugin.so` (`my_plugin.dll` on Windows,
`libmy_plugin.dylib` on macOS).

**C and C++.** Add the headers to the include path, or with CMake:

```cmake
add_subdirectory(hoxorion-sdk)
target_link_libraries(my_plugin PRIVATE hoxorion::cpp)   # or hoxorion::c
```

Nothing is linked: the headers are the whole SDK. `-DHOXORION_SDK_EXAMPLES=ON` builds the C
and C++ examples.

Drop the built library into the server's `plugins/` folder.

## Quick start

### Rust

```rust
use hoxorion_sdk::prelude::*;

struct Hello;
impl Plugin for Hello {
    fn new() -> Self { Hello }
    fn on_load(&mut self) { log::info("hello loaded"); }
}

/// native Hello_Greet(const name[], out[], size = sizeof(out));
#[native("Hello_Greet")]
fn greet(name: AmxStr, out: AmxBuf) -> usize {
    out.write(&format!("Hello, {name}!"));
    name.chars().count()
}

/// native Hello_Divide(a, b);
#[native("Hello_Divide")]
fn divide(a: Cell, b: Cell) -> Result<Cell, String> {
    a.checked_div(b).ok_or_else(|| format!("cannot divide {a} by {b}"))
}

hoxorion_plugin! {
    plugin: Hello,
    natives: [greet, divide],
}
```

`#[native]` reads the arguments off the function's signature; the macro writes the exports
and catches panics. A native may take `&Amx` first (the script calling it), then
`Cell`/`i64`, `i32`, `bool`, `f32`, `f64`, `AmxStr` (a string), `AmxBuf` (a string to fill,
with its size after it), `AmxArray` (an array, with its size after it) and `AmxRef` (a
`&value`): any type implementing `FromArg`. It returns `Cell`, `i32`, `u32`, `usize`,
`bool`, `f32`/`f64` (a `Float:` of the script's width), `()` (1), or a `Result` of those:
an `Err` is logged with the script's file and line, and the script gets 0.

### C++

```cpp
#include <hoxorion/plugin.hpp>

struct Hello : hoxorion::Plugin {
    void on_load() override { hoxorion::log::info("hello loaded"); }
};

// Typed: the arguments are read for it, the result becomes the cell.
static size_t greet(hoxorion::Amx &, const std::string &name, hoxorion::Buffer out) {
    out.write("Hello, " + name + "!");
    return name.size();
}

static int32_t divide(int32_t a, int32_t b) {
    if (b == 0) throw hoxorion::Error("division by zero");   // logged with the line; 0
    return a / b;
}

HX_PLUGIN(Hello, HX_NATIVE("Hello_Greet", greet), HX_NATIVE("Hello_Divide", divide))
```

A native is either raw, `HxCell f(Amx &, Args &)`, or typed: `Amx &` optionally first, then
`HxCell`, `int32_t`, `bool`, `float`, `double`, `std::string`, `Buffer`, `Array` and `Ref`;
it returns an integer, `bool`, a float (a `Float:` of the script's width) or `void`. A
missing argument or a thrown exception is logged with the script's file and line, and the
script gets 0: nothing thrown ever leaves the plugin.

### C

```c
#include <hoxorion/plugin.h>

static const HxHostApi *host;

static HxCell add(HxAmx *amx, const HxCell *params) {
    HxCell a, b;   /* a missing argument is logged with the script's line */
    if (!hx_arg(host, amx, params, 1, "Hello_Add", &a) || !hx_arg(host, amx, params, 2, "Hello_Add", &b))
        return 0;
    return a + b;
}

HX_EXPORT uint32_t hoxorion_plugin_abi_version(void) { return HX_ABI_VERSION; }
HX_EXPORT bool hoxorion_plugin_load(const HxHostApi *h) {
    if (!h || h->size < HX_HOST_API_BASE_SIZE) return false;
    host = h;
    return true;
}
HX_EXPORT void hoxorion_plugin_amx_load(HxAmx *amx) {
    host->register_native(amx, "Hello_Add", add);
}
```

`hx_caller` gives where the script called the running native. Exporting
`hoxorion_plugin_natives` (a `HxNativeInfo` list: names and argument letters) lets the server
describe the natives, as the C++ and Rust SDKs do on their own.

Each language keeps an example plugin in its folder: `rust/examples/hello` (`cargo build`
there), `c/examples` and `cpp/examples`.

## What a plugin can do

### Scripts

- **Natives.** Registered when a script loads, called like any other native. Strings,
  buffers, arrays and references are read and written through the server, which checks
  every address: a script cannot steer a plugin outside its own memory.
- **Call a public, with arguments.** Integers, floats, strings, arrays and `&` references
  that are written back (`Amx::call_public`, `call_public` in C++ and C).
- **Call any native the script has** (`call_native`): the server's whole API, with every
  argument checked exactly as a script's own call is.
- **Callbacks it calls, declared once.** `#[callback("OnHelloDone")] fn hello_done(value: i64) {}`
  gives `hello_done(amx, value)` and `hello_done_all(value)`, typed, and a `forward` in the
  include (C++: `hoxorion::Callback<…>` with `HX_CALLBACKS`; C: `hoxorion_plugin_callbacks`).
- **Its include, written or checked.** `hoxorion_plugin!` lists every native with the types
  it reads in `HOXORION_NATIVES`. `include::declarations` writes an `.inc` from it, with each
  native's and callback's documentation and argument names; `include::compare` checks one
  kept by hand (names, argument counts and shapes), so a test fails when the two drift. From
  outside, `hoxorion-server include <plugin>` prints the declarations of a plugin in any
  language, and `--check <file.inc>` fails on drift.

### Events

- **The tick and players.** `on_tick` once per server tick; `on_player_connect` before the
  scripts hear of a player, `on_player_disconnect` after.
- **Every event.** `on_event` hears each callback the server raises on the scripts
  (`OnPlayerText`, `OnPlayerDeath`, …) with the arguments they get, just before they do.
  It only observes.
- **Stop a player's request.** `allow_event` is asked before the scripts hear `OnPlayerText`,
  `OnPlayerCommandText` or `OnDialogResponse`; `false` stops it as a filterscript run first
  would: the line is not sent, the command counts as handled. Only those three: a player
  joining or leaving, and what the server found in their game, always reach the gamemode.

### Threads and state

- **Its own threads.** Scripts run only on the server's script thread. Work done elsewhere
  comes back through `post`, which any thread may call; the task runs at the next tick, and
  from there a script is reached by the id the plugin kept (`scripts::with`,
  `hoxorion::with_script`). `post_after` does the same after a delay. Every task taken runs
  exactly once (one still waiting when the server stops runs then), so what it holds is
  always freed.
- **Its own state, from anywhere.** `Hello::with(|h| …)` reaches the plugin from a native;
  `Hello::post_with(|h| …)` hands it work from a thread of its own, run on the script thread.

### Work off the script thread

The same in the three languages: Rust (`work`, `timer`, `handles`, `config`), C++
(`hoxorion/work.hpp`) and C (`hoxorion/work.h`).

- **A pool of threads.** `Pool::new("mysql", 4, 256)` (C++ `Pool`, C `hx_pool_new`): a fixed
  set of threads, each holding at most `capacity` jobs waiting; a job past that is refused,
  not piled up. `run_keyed(key, job)` runs the jobs of one key (a player, a file) on one
  thread, in the order given; `run_then(job, done)` hands the result to the script thread.
  Dropping the pool runs what is queued, then ends its threads.
- **A reply to the script that asked.** In a native, `amx.reply("OnQueryDone")` (C++
  `Reply::to`, C `hx_reply_to`) names the script and a public of it; `reply.send(args)` from
  any thread calls it at the next tick, with owned arguments. A script gone meanwhile is not
  called.
- **Timers.** `timer::every(interval, f)` and `timer::after(delay, f)` (C `hx_timer_every`,
  `hx_timer_after`) run on the script thread until `cancel()`; the next run counts from the
  end of the one before.
- **Handles.** `HandleMap` (C `HxHandleMap`) gives a value a number a script keeps, from 1,
  fitting a 32-bit cell; a removed one is not given again until every other has been.
- **Settings.** `Config::for_plugin()` reads `plugins/<name>.env` (C++ `Config::load`, C
  `hx_config_load`): `KEY=value`, comments, quotes; a variable in the environment wins.
- **Slow natives, reported.** A native holding the script thread past 50 ms is logged with
  where the script called it, at most once a minute (`set_slow_native`,
  `HOXORION_PLUGIN_SLOW_NATIVE_MS`; in C, `hx_native_done` at the native's end).

### Logging

- **The server's log**, from any thread, under the plugin's name: `log::info`, `warn`,
  `error` and `debug`. `log::set_level` changes how much is said, at any time. With the
  `log` feature (Rust), lines written through the `log` crate, by the plugin or the crates
  it uses, go there too.
- **A file of its own.** `log::to_file(LogFile::new("logs/plugins/name.log").rotate_at(bytes).keep(copies))`
  keeps one beside the server's log, rotated by size, with UTC times, written on its own
  thread so logging never waits on the disk. Lines are `plain` or `json`, a format of the
  plugin's own, or a template (`"{time} | {level:>5} | {text}"`); with the `gzip` feature,
  rotated copies are compressed. Any `log::Sink` the plugin adds hears every line too.
  C++: `log::to_file(path, rotate_at, keep)`; C: `hoxorion/log_file.h` (`hx_log_file_open`,
  `hx_log_to`).
- **Lines that repeat, throttled.** `log::throttled(level, key, every, text)` (C
  `hx_log_throttled`) writes at most once per `every` for a key, and the next line says how
  many it held back.
- **Its level from the environment.** `HOXORION_PLUGIN_LOG=mysql=debug,*=warn` sets a
  plugin's log level without rebuilding it (read at load in Rust; `log::apply_env` in C++).

### Diagnostics

- **Know where the script called it.** From inside a native, `Amx::caller()` gives the
  native, the script's function, file and line, and each caller in turn (names and lines
  when the script was compiled with `-d3`). A Rust native whose argument is missing logs
  that, with the line, on its own.
- **Follow a script line by line.** `amx.add_debug_hook(|amx, at| …)` is called at every
  line a script compiled with `-d2`/`-d3` runs, with its registers (`Registers`); inside it,
  `amx.locate(at.cip)` names the line (`run (mode.pwn:12)`) and `amx.caller()` the chain to
  it, and returning `false` stops the script. The base of a debugger, a profiler or a
  coverage tool. `remove_debug_hook` takes it off; remove it in `on_script_unload` at the
  latest. C: `add_debug_hook`/`remove_debug_hook`/`locate` in the host table; C++:
  `Amx::add_debug_hook` with any callable.
- **Bug reports to Sentry.** With the `sentry` feature, `report::start(Report::new(dsn))`
  sends panics (with their stack trace) and error lines (with the script's file and line)
  to the author's Sentry project, the lines before them as breadcrumbs, tagged with the
  plugin, its version, the SDK and the ABI. Nothing names the machine or a person. The
  operator decides: `HOXORION_PLUGIN_REPORTS=off` turns every plugin's reports off,
  `HOXORION_SENTRY_DSN` sends them to the operator's own project instead.
- **Say who it is.** `hoxorion_plugin!` exports the plugin's name, version, repository and
  authors from its `Cargo.toml`, with the SDK version it was built with
  (`hoxorion_sdk::VERSION`); the server writes them in the log as the plugin loads, and warns
  when the SDK differs from its own. C and C++: `HX_PLUGIN_INFO(name, version, repository,
  authors)`.
- **Measured by the server.** The server times every plugin's natives, tick and events. The
  console's `plugins` verb lists, per plugin, how many calls of each, their average, the
  longest and the total; `plugins reset` measures from now.

### Safety and testing

- **Survive its own bugs.** A panic (Rust) or an exception (C++) in an entry point is caught
  and logged with its message, and the plugin keeps running, a panic whose payload panics
  again as it is dropped included. A call that would re-enter the plugin on the same thread
  is skipped rather than locking the server.
- **A handle kept is refused, not followed.** A script handle is lent for the call it came
  in. One kept past it and used later is refused (and said once in the log) rather than
  followed into a script that may be gone; keep the script's id (`Amx::id`) instead.
- **Tests without a server.** With the `testing` feature (in `[dev-dependencies]`),
  `hoxorion_sdk::testing::Server` loads the plugin in `cargo test`: natives called, strings
  and arrays read back, publics answered, posted tasks run, log lines kept. See
  `rust/examples/hello`.

## The contract

### How long each pointer lives

What crosses between the server and a plugin is pointers, and each is valid for a set time.
The Rust SDK keeps to these by itself; in C and C++ they are the plugin's to keep.

| Pointer | Given by | Valid |
| --- | --- | --- |
| the host table (`HxHostApi`) | server, at load | until the plugin unloads |
| a script handle (`HxAmx *`) in a native, `amx_load` or `amx_unload` | server | for that call only |
| a script handle from `script(id)` | server | until the entry point it was asked in (tick, player event, posted task) returns |
| a native's `params` | server | for that call only |
| the text of `log`, `set_string`, a call's name | plugin | for that call: the server copies what it keeps |
| a call's `HxValue`s and their `data` | plugin | for that call: strings and arrays are copied onto the script's heap and the `OUT_` ones written back before it returns |
| a buffer for `get_string`, `get_array`, `caller` | plugin | for that call; the server writes at most `cap` bytes or `count` cells |
| the `user` of `post`/`post_after` | plugin | until its task runs: at a tick, or at shutdown before the plugin unloads (with no script reachable then); a task refused (`false`) never runs, so `user` is still the plugin's to free |
| `HxPluginInfo`, `HxNativeInfo` and their strings | plugin | until the plugin unloads (static data, as `HX_PLUGIN_INFO` and the macros write them) |

A handle used past its time is refused, not followed: every host function answers as for
no script (`false`, `-1`, `HX_CALL_FAILED`, 32 cell bits) and the server says so once in its
log. To reach a script later, keep its **id** (`script_id`) and ask for it again with
`script(id)` (`Amx::id` and `script::with` in Rust).

Names a plugin hands over (a native, a callback, an argument) must be Pawn names: a letter,
`_` or `@`, then letters, digits, `_` or `@`, at most 63 bytes. Any other is refused, since
the include written from it could not be read, or would say more than a name.

### Text

Plugins send and receive text as UTF-8, always. What the scripts hold is the server's
concern: `[pawn] encoding` in its `server.toml` says what their sources are written in
(`utf-8`, the default, which also reads a script saved in the old Western code page, or a
legacy code page such as `windows-1251` for scripts from SA-MP), and the server converts
both ways. A plugin never converts.

### Cells and floats

A cell crosses the boundary as **64 bits**, whatever the script's own width: a plugin built
once serves 32-bit and 64-bit scripts alike. A value that does not fit the script's cell is
refused, never cut.

A float is the one thing whose encoding depends on the width: a 32-bit script keeps a
`float`'s bits in its cell, a 64-bit one a `double`'s. Read and write floats through the
SDK (`next_f64`, `float_cell`, `hx_float_to_cell`), never by casting a cell.

### Compatibility

The table the server hands a plugin only ever grows at the end, and says how large it is,
so a plugin can tell whether a function it was built against exists on an older server
(`HX_HAS` in C). A change that breaks the contract changes `ABI_VERSION`, and the server
refuses a plugin built for another.

## Building and testing

The Rust SDK, in `rust/`:

```sh
cargo test --all-features
cargo clippy --all-targets --all-features -- -D warnings
cargo +nightly miri test --features testing,log --lib
```

The C and C++ headers are tested by a stand-in server, `tests/host.c`, which loads a test
plugin in each language and drives it through every export: strings, arrays, references,
calls back into the host, events, work posted from other threads, exceptions, and a clean
stop. It runs under the sanitizers, so a leak, an overflow, undefined behaviour or a data
race fails it:

```sh
cmake -S . -B build -DHOXORION_SDK_TESTS=ON -DHOXORION_SDK_SANITIZE=address,undefined
cmake --build build && ctest --test-dir build --output-on-failure
```

`-DHOXORION_SDK_SANITIZE=thread` checks for data races instead. CI runs both, with GCC and
Clang. The server's own tests load a plugin in each language through the real loader, and
check the C headers' layout against the Rust SDK's field by field.

What the SDK reads from outside the plugin (an include on disk, a description another
plugin hands over, a float of either width) is fuzzed with libFuzzer:

```sh
cd rust/fuzz && cargo +nightly fuzz run include_compare   # also: described, float_cells
```

The server's side of the table (every host function, with any address, count, null pointer
or value kind a plugin could pass) is driven by a seeded random test in its own suite;
`HOXORION_FUZZ_SEED` and `HOXORION_FUZZ_ROUNDS` repeat or lengthen it.

Dependencies are checked with `cargo deny check` in `rust/` (`deny.toml`): every license in
the graph is permissive, so nothing the SDK brings binds a plugin; RustSec advisories,
yanked crates and unknown sources fail the check.

## Contributing

See [CONTRIBUTING.md](https://github.com/Hoxorion/.github/blob/master/CONTRIBUTING.md) for
development and review requirements. Each commit's `Signed-off-by` certifies the
[DCO](https://github.com/Hoxorion/hoxorion-sdk/blob/master/DCO) and accepts the
[CLA](https://github.com/Hoxorion/hoxorion-sdk/blob/master/CLA.md). Commits to `master` are
signed and arrive through pull requests that pass CI.

Changes are recorded in [CHANGELOG.md](https://github.com/Hoxorion/hoxorion-sdk/blob/master/CHANGELOG.md).

## License

Copyright © 2026 NullSablex and the Hoxorion contributors.

Licensed under the [Apache License, Version 2.0](https://github.com/Hoxorion/hoxorion-sdk/blob/master/LICENSE).
Third-party dependencies keep their own licenses and notices.

<p align="center">
  <a href="https://feitonobrasil.dev.br">
    <img src="https://selo.feitonobrasil.dev.br/en/colorido/1x.svg" alt="Made in Brazil" height="56">
  </a>
  <br>
  <sub>Seal by <a href="https://github.com/ctresb/feitonobrasil">Feito no Brasil</a></sub>
</p>
