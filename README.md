# hoxorion-sdk

The Hoxorion plugin SDK: what a plugin is written against, in **Rust, C or C++**.

A plugin is a shared library (`.so` on Linux, `.dll` on Windows, `.dylib` on macOS) that the server loads from
`plugins/`. It adds natives that scripts call, calls back into scripts, hears the server's
tick and players coming and going, and can do slow work on threads of its own.

The contract between the server and a plugin is a C table of functions. This repository
holds that contract in three forms, kept identical:

| You write in | You use | You need |
|---|---|---|
| Rust | the `hoxorion-sdk` crate in `rust/` | Rust |
| C | `c/include/hoxorion/plugin.h` | any C11 compiler |
| C++ | `cpp/include/hoxorion/plugin.hpp` | any C++17 compiler |

The server cannot tell the three apart. Its tests build a plugin in each and load them, so
the headers and the crate cannot drift apart without a test failing.

## A plugin in Rust

```toml
[lib]
crate-type = ["cdylib"]

[dependencies]
hoxorion-sdk = { git = "https://github.com/Hoxorion/hoxorion-sdk" }   # the crate is in rust/; cargo finds it
```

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
and catches panics. A native may take `&Amx` first (the script calling it), then:
`Cell`/`i64`, `i32`, `bool`, `f32`, `f64`, `AmxStr` (a string), `AmxBuf` (a string to fill,
with its size after it), `AmxArray` (an array, with its size after it) and `AmxRef` (a
`&value`) — any type implementing `FromArg`. It returns `Cell`, `i32`, `u32`, `usize`,
`bool`, `f32`/`f64` (a `Float:` of the script's width), `()` (1), or a `Result` of those:
an `Err` is logged with the script's file and line, and the script gets 0.

Logging: `log::info`/`warn`/`error`/`debug` go to the server's log under the plugin's name.
`log::set_level` changes how much is said, at any time. `log::to_file(LogFile::new(
"logs/plugins/name.log").rotate_at(bytes).keep(copies))` also keeps a file of the plugin's
own, rotated by size, with UTC times, written on its own thread so logging never waits on the
disk.

## A plugin in C++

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

Header-only; nothing to link. A native is either raw, `HxCell f(Amx &, Args &)`, or typed:
`Amx &` optionally first, then `HxCell`, `int32_t`, `bool`, `float`, `double`,
`std::string`, `Buffer`, `Array` and `Ref`; it returns an integer, `bool`, a float (a
`Float:` of the script's width) or `void`. A missing argument or a thrown exception is
logged with the script's file and line, and the script gets 0 — nothing thrown ever leaves
the plugin. `log::set_level` and `log::to_file(path, rotate_at, keep)` work as in Rust.

## A plugin in C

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

`hx_caller` gives where the script called the running native. `hoxorion/log_file.h` keeps a
log file of the plugin's own, rotated by size (`hx_log_file_open`, `hx_log_to`), from one
thread. Exporting `hoxorion_plugin_natives` (a `HxNativeInfo` list: names and argument
letters) lets the server describe the natives, as the C++ and Rust SDKs do on their own.

Each language keeps its own folder, with an example plugin in it: `rust/examples/hello`
(`cargo build` there), `c/examples` and `cpp/examples`. For CMake, `add_subdirectory` this
repository and link `hoxorion::c` or `hoxorion::cpp`; `-DHOXORION_SDK_EXAMPLES=ON` builds
the C and C++ examples.

## What a plugin can do

- **Natives.** Registered when a script loads, called like any other native. Strings,
  buffers, arrays and references are read and written through the server, which checks
  every address: a script cannot steer a plugin outside its own memory.
- **Call a public, with arguments.** Integers, floats, strings, arrays and `&` references
  that are written back (`Amx::call_public`, `call_public` in C++ and C).
- **Call any native the script has** (`call_native`) — the server's whole API, with every
  argument checked exactly as a script's own call is.
- **The tick and players.** `on_tick` once per server tick; `on_player_connect` before the
  scripts hear of a player, `on_player_disconnect` after.
- **Every event.** `on_event` hears each callback the server raises on the scripts
  (`OnPlayerText`, `OnPlayerDeath`, …) with the arguments they get, just before they do.
  It only observes.
- **Its own threads.** Scripts run only on the server's script thread. Work done elsewhere
  comes back through `post`, which any thread may call; the task runs at the next tick, and
  from there a script is reached by the id the plugin kept (`scripts::with`,
  `hoxorion::with_script`). `post_after` does the same after a delay. Every task taken runs
  exactly once — one still waiting when the server stops runs then — so what it holds is
  always freed.
- **The server's log**, from any thread, under the plugin's name. With the `log` feature
  (Rust), lines written through the `log` crate — by the plugin or the crates it uses — go
  there too.
- **Know where the script called it.** From inside a native, `Amx::caller()` gives the
  native, the script's function, file and line, and each caller in turn (names and lines
  when the script was compiled with `-d3`). An error message can point at the line to fix;
  a Rust native whose argument is missing logs that, with the line, on its own.
- **Its include, written or checked.** `hoxorion_plugin!` lists every native with the types
  it reads in `HOXORION_NATIVES`. `include::declarations` writes an `.inc` from it;
  `include::compare` checks one kept by hand — names, argument counts and shapes — so a
  test fails when the two drift. From outside, `hoxorion-server include <plugin>` prints
  the declarations of a plugin in any language, and `--check <file.inc>` fails on drift.
- **Its own state, from anywhere.** `Hello::with(|h| …)` reaches the plugin from a native;
  `Hello::post_with(|h| …)` hands it work from a thread of its own, run on the script thread.
- **Callbacks it calls, declared once.** `#[callback("OnHelloDone")] fn hello_done(value: i64) {}`
  gives `hello_done(amx, value)` and `hello_done_all(value)`, typed, and a `forward` in the
  include (C++: `hoxorion::Callback<…>` with `HX_CALLBACKS`; C: `hoxorion_plugin_callbacks`).
  The include also carries each native's and callback's documentation and argument names.
- **Stop a player's request.** `allow_event` is asked before the scripts hear `OnPlayerText`,
  `OnPlayerCommandText` or `OnDialogResponse`; `false` stops it as a filterscript run first
  would — the line is not sent, the command counts as handled. Only those three: a player
  joining or leaving, and what the server found in their game, always reach the gamemode.
- **Logs of its own.** Beside the server's log: a file rotated by size (`plain` or `json`
  lines, or a format of its own; with the `gzip` feature, rotated copies compressed), and
  any `log::Sink` the plugin adds.
- **Say who it is.** `hoxorion_plugin!` exports the plugin's name, version, repository and
  authors from its `Cargo.toml`, with the SDK version it was built with
  (`hoxorion_sdk::VERSION`); the server writes them in the log as the plugin loads, and warns
  when the SDK differs from its own. C and C++: `HX_PLUGIN_INFO(name, version, repository,
  authors)`.
- **Its level from the environment.** `HOXORION_PLUGIN_LOG=mysql=debug,*=warn` sets a
  plugin's log level without rebuilding it (read at load in Rust; `log::apply_env` in C++).
- **Bug reports to Sentry.** With the `sentry` feature, `report::start(Report::new(dsn))`
  sends panics (with their stack trace) and error lines (with the script's file and line)
  to the author's Sentry project, the lines before them as breadcrumbs, tagged with the
  plugin, its version, the SDK and the ABI. Nothing names the machine or a person. The
  operator decides: `HOXORION_PLUGIN_REPORTS=off` turns every plugin's reports off,
  `HOXORION_SENTRY_DSN` sends them to the operator's own project instead.
- **Follow a script line by line.** `amx.add_debug_hook(|amx, at| …)` is called at every
  line a script compiled with `-d2`/`-d3` runs, with its registers (`Registers`); inside it,
  `amx.locate(at.cip)` names the line (`run (mode.pwn:12)`) and `amx.caller()` the chain to
  it, and returning `false` stops the script. The base of a debugger, a profiler or a
  coverage tool. `remove_debug_hook` takes it off and frees it; remove it in
  `on_script_unload` at the latest. C: `add_debug_hook`/`remove_debug_hook`/`locate` in
  the host table; C++: `Amx::add_debug_hook` with any callable.
- **Lines in its own shape.** `LogFile::template("{time} | {level:>5} | {text}")` writes
  the plugin's file from a template — `{time}`, `{level}`, `{text}`, `{plugin}`, each with
  an optional `:<n`, `:>n` or `:^n` width.
- **Tests without a server.** With the `testing` feature (in `[dev-dependencies]`),
  `hoxorion_sdk::testing::Server` loads the plugin in `cargo test`: natives called, strings
  and arrays read back, publics answered, posted tasks run, log lines kept. See
  `rust/examples/hello`.
- **A handle kept is refused, not followed.** A script handle is lent for the call it came
  in. One kept past it and used later is refused (and said once in the log) rather than
  followed into a script that may be gone; keep the script's id (`Amx::id`) instead.
- **Survive its own bugs.** A panic (Rust) or an exception (C++) in an entry point is caught
  and logged with its message, and the plugin keeps running — a panic whose payload panics
  again as it is dropped included. A call that would re-enter the plugin on the same thread
  is skipped rather than locking the server.

## How long each pointer lives

What crosses between the server and a plugin is pointers, and each is valid for a set time.
The Rust SDK keeps to these by itself; in C and C++ they are the plugin's to keep.

| pointer | given by | valid |
|---|---|---|
| the host table (`HxHostApi`) | server, at load | until the plugin unloads |
| a script handle (`HxAmx *`) in a native, `amx_load` or `amx_unload` | server | for that call only |
| a script handle from `script(id)` | server | until the entry point it was asked in (tick, player event, posted task) returns |
| a native's `params` | server | for that call only |
| the text of `log`, `set_string`, a call's name | plugin | for that call: the server copies what it keeps |
| a call's `HxValue`s and their `data` | plugin | for that call: strings and arrays are copied onto the script's heap and the `OUT_` ones written back before it returns |
| a buffer for `get_string`, `get_array`, `caller` | plugin | for that call; the server writes at most `cap` bytes or `count` cells |
| the `user` of `post`/`post_after` | plugin | until its task runs — at a tick, or at shutdown before the plugin unloads (with no script reachable then); a task refused (`false`) never runs, so `user` is still the plugin's to free |
| `HxPluginInfo`, `HxNativeInfo` and their strings | plugin | until the plugin unloads (static data, as `HX_PLUGIN_INFO` and the macros write them) |

A handle used past its time is refused, not followed: every host function answers as for
no script (`false`, `-1`, `HX_CALL_FAILED`, 32 cell bits) and the server says so once in its log. To
reach a script later, keep its **id** (`script_id`) and ask for it again with `script(id)`
(`Amx::id` and `script::with` in Rust).

Names a plugin hands over (a native, a callback, an argument) must be Pawn names: a letter,
`_` or `@`, then letters, digits, `_` or `@`, at most 63 bytes. Any other is refused, since
the include written from it could not be read, or would say more than a name.

## Text

Plugins send and receive text as UTF-8, always. What the scripts hold is the server's
concern: `[pawn] encoding` in its `server.toml` says what their sources are written in —
`utf-8` (the default, which also reads a script saved in the old Western code page) or a
legacy code page such as `windows-1251` for scripts from SA-MP — and the server converts
both ways. A plugin never converts.

## Cells and floats

A cell crosses the boundary as **64 bits**, whatever the script's own width: a plugin built
once serves 32-bit and 64-bit scripts alike. A value that does not fit the script's cell is
refused, never cut.

A float is the one thing whose encoding depends on the width — a 32-bit script keeps a
`float`'s bits in its cell, a 64-bit one a `double`'s. Read and write floats through the
SDK (`next_f64`, `float_cell`, `hx_float_to_cell`), never by casting a cell.

## Compatibility

The table the server hands a plugin only ever grows at the end, and says how large it is,
so a plugin can tell whether a function it was built against exists on an older server
(`HX_HAS` in C). A change that breaks the contract changes `ABI_VERSION`, and the server
refuses a plugin built for another.

## Tests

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
Clang. The Rust SDK is tested with `cargo test` in `rust/`, and under Miri
(`cargo +nightly miri test --features testing,log --lib`); the server's own tests load a
plugin in each language through the real loader, and check the C headers' layout against
the Rust SDK's field by field.

What the SDK reads from outside the plugin (an include on disk, a description another
plugin hands over, a float of either width) is fuzzed with libFuzzer:

```sh
cd rust/fuzz && cargo +nightly fuzz run include_compare   # also: described, float_cells
```

The server cannot be linked by `cargo fuzz`, so its side of the table (every host function,
with any address, count, null pointer or value kind a plugin could pass) is driven by a
seeded random test in its own suite; `HOXORION_FUZZ_SEED` and `HOXORION_FUZZ_ROUNDS` repeat
or lengthen it.

Dependencies are checked with `cargo deny check` in `rust/` (`deny.toml`): every license
in the graph is permissive, so nothing the SDK brings binds a plugin; RustSec advisories,
yanked crates and unknown sources fail the check.

## Measuring a plugin

The server times every plugin's natives, tick and events. The console's `plugins` verb
lists, per plugin, how many calls of each, their average, the longest and the total;
`plugins reset` measures from now — to see which plugin weighs on the script thread.

## License

Apache-2.0 (see [`LICENSE`](LICENSE)). Contributions under the [CLA](CLA.md) and the
[DCO](DCO). Copyright © 2026 NullSablex and the Hoxorion contributors.
