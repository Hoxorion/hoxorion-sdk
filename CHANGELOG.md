# Changelog

All notable changes to the Hoxorion plugin SDK. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[Semantic Versioning](https://semver.org/). The Rust crates `hoxorion-sdk` and
`hoxorion-macros` and the C and C++ headers are released together, under one version.

## [Unreleased]

### Added

- A bounded pool of threads of the plugin's own, with keyed lanes that run the jobs of one
  key in order, and results handed back to the script thread: `work::Pool` in Rust, `Pool`
  in C++, `HxPool` in C.
- A reply to the script that called a native, called later from any thread with owned
  arguments: `Amx::reply` and `Reply`, `Reply::to`, `hx_reply_to` and `hx_reply_send`.
- Timers on the script thread, once or repeating, cancellable: `timer::after` and
  `timer::every`, and `hx_timer_after`, `hx_timer_every` in C.
- Handles for scripts: `HandleMap`, and `HxHandleMap` in C.
- Settings from a `.env` file, the environment winning over it: `Config`, and `HxConfig`
  in C.
- Throttled logging: `log::throttled`, and `hx_log_throttled` in C.
- Slow natives reported: a native that holds the script thread past 50 ms is logged with
  where the script called it, at most once a minute (`set_slow_native`,
  `HOXORION_PLUGIN_SLOW_NATIVE_MS`; `hx_native_done` in C).

## [0.1.0] - 2026-12-27

The first release.

### Added

- The plugin contract, plugin ABI version 1: a C table of functions the server hands each
  plugin, in three forms kept identical: the `hoxorion-sdk` crate for Rust, `plugin.h` for
  C11 and the header-only `plugin.hpp` for C++17.
- Natives, registered when a script loads. In Rust and C++ they are typed: the arguments
  and the return value are read from the function's signature.
- Calls into scripts: publics and any native the script has, with integers, floats,
  strings, arrays and values passed by reference.
- The server's tick, players connecting and disconnecting, and every callback the server
  raises, heard before the scripts.
- Filtering a player's text, command or dialog response before the scripts hear it.
- Work on the plugin's own threads, handed back to the script thread to run there, now or
  after a delay; every task accepted runs exactly once, including at shutdown.
- Logging to the server's log under the plugin's name, from any thread; in Rust, a bridge
  for the `log` crate, levels from `HOXORION_PLUGIN_LOG`, and files of the plugin's own,
  rotated by size, written on a thread of their own, and optionally kept as `.gz`.
- Where a native was called from, by script file and line, and a hook to follow a script
  line by line.
- The plugin's include file, written from its natives and callbacks with their
  documentation, or compared with an existing one.
- Panics and C++ exceptions caught at the boundary: a failing plugin is reported and never
  takes the server down.
- For Rust: a server in miniature to test a plugin with `cargo test` (`testing` feature),
  and bug reports to Sentry (`sentry` feature).

[0.1.0]: https://github.com/Hoxorion/hoxorion-sdk/releases/tag/v0.1.0
