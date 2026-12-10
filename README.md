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
fn greet(_amx: &Amx, name: AmxStr, out: AmxBuf) -> Cell {
    out.write(&format!("Hello, {name}!"));
    name.chars().count() as Cell
}

hoxorion_plugin! {
    plugin: Hello,
    natives: [ "Hello_Greet" => greet(AmxStr, AmxBuf) ],
}
```

The macro writes the exports, reads the arguments and catches panics. The argument types
it takes are `Cell`/`i64`, `i32`, `bool`, `f32`, `f64`, `AmxStr` (a string), `AmxBuf` (a
string to fill, with its size after it), `AmxArray` (an array, with its size after it) and
`AmxRef` (a `&value`).

## A plugin in C++

```cpp
#include <hoxorion/plugin.hpp>

struct Hello : hoxorion::Plugin {
    void on_load() override { hoxorion::log::info("hello loaded"); }
};

static HxCell greet(hoxorion::Amx &, hoxorion::Args &args) {
    auto name = args.next_string();
    auto out = args.next_buffer();
    if (!name || !out) return 0;
    out->write("Hello, " + *name + "!");
    return static_cast<HxCell>(name->size());
}

HX_PLUGIN(Hello, HX_NATIVE("Hello_Greet", greet))
```

Header-only; nothing to link. Every exception is caught at the boundary, so one that is
thrown becomes a native that returned 0, never a server that fell over.

## A plugin in C

```c
#include <hoxorion/plugin.h>

static const HxHostApi *host;

static HxCell add(HxAmx *amx, const HxCell *params) {
    (void)amx;
    return params[0] < 2 ? 0 : params[1] + params[2];   /* params[0] is the count */
}

HX_EXPORT uint32_t hoxorion_plugin_abi_version(void) { return HX_ABI_VERSION; }
HX_EXPORT bool hoxorion_plugin_load(const HxHostApi *h) { host = h; return true; }
HX_EXPORT void hoxorion_plugin_amx_load(HxAmx *amx) {
    host->register_native(amx, "Hello_Add", add);
}
```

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
- **The server's log**, from any thread, under the plugin's name.
- **Survive its own bugs.** A panic (Rust) or an exception (C++) in an entry point is caught
  and logged, and the plugin keeps running; a call that would re-enter the plugin on the
  same thread is skipped rather than locking the server.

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
Clang. The Rust SDK is tested with `cargo test` in `rust/`; the server's own tests load a
plugin in each language through the real loader.

## License

Apache-2.0 (see [`LICENSE`](LICENSE)). Contributions under the [CLA](CLA.md) and the
[DCO](DCO). Copyright © 2026 NullSablex and the Hoxorion contributors.
