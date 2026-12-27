// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors

//! Hoxorion plugin SDK — the plugin ↔ server contract.
//!
//! A plugin is a separately compiled `.so`/`.dll` loaded at runtime, so server and plugin
//! must share a **stable binary contract**. It is written in C terms (`extern "C"` +
//! `#[repr(C)]`), which is what lets a plugin be written in Rust, C or C++ alike:
//!
//! - **Rust:** this crate. [`safe`] and [`prelude`] are what an author writes against, and
//!   [`hoxorion_macros::hoxorion_plugin`] generates the exports.
//! - **C:** `c/include/hoxorion/plugin.h`, the same contract as this file, field for field.
//! - **C++:** `cpp/include/hoxorion/plugin.hpp`, a header-only layer over the C one.
//!
//! The three are held to each other by a test that builds a plugin in C and loads it in
//! the server: a field out of place fails there, not on somebody's server.
//!
//! # Writing one in Rust
//!
//! ```ignore
//! use hoxorion_sdk::prelude::*;
//!
//! struct Hello;
//! impl Plugin for Hello {
//!     fn new() -> Self { Hello }
//!     fn on_load(&mut self) { log::info("hello loaded"); }
//! }
//!
//! fn greet(_amx: &Amx, name: AmxStr, out: AmxBuf) -> Cell {
//!     out.write(&format!("Hello, {name}!"));
//!     name.len() as Cell
//! }
//!
//! hoxorion_plugin! {
//!     plugin: Hello,
//!     natives: [ "Hello_Greet" => greet(AmxStr, AmxBuf) ],
//! }
//! ```
//!
//! # Guarantees
//!
//! **Stable.** Everything crossing the boundary is `#[repr(C)]` or a primitive. [`HostApi`]
//! evolves **append-only**: fields are only ever added at the end. The table carries its own
//! `size`, so a plugin built against a newer table finds out that an older server lacks a
//! function instead of reading past the end of it. Incompatible changes bump
//! [`ABI_VERSION`] and are refused at load.
//!
//! **One build for every script.** A cell crosses the boundary as 64 bits whatever the
//! script's own width, and the server widens and narrows it. A float's encoding does
//! depend on the width (a 32-bit script keeps an `f32`'s bits in its cell), so floats are
//! read and written through the SDK, which asks [`HostApi::cell_bits`].
//!
//! **Safe.** The server bounds-checks every access to a script's memory, so a script cannot
//! make a plugin read or write outside it. Every Rust shim **catches panics** at the
//! boundary, so a buggy plugin cannot unwind into the server.
//!
//! **One thread for scripts.** Scripts run only on the server's script thread. A plugin
//! doing slow work on its own thread hands the result back with [`HostApi::post`], and the
//! server runs it on that thread at its next tick.

pub mod config;
pub mod handles;
pub mod include;
pub mod log_file;
#[cfg(feature = "sentry")]
pub mod report;
pub mod safe;
#[cfg(feature = "testing")]
pub mod testing;
pub mod timer;
pub mod work;

/// Everything a plugin author needs, in one import.
pub mod prelude {
    pub use crate::Cell;
    pub use crate::config::Config;
    pub use crate::handles::HandleMap;
    pub use crate::log_file::LogFile;
    pub use crate::safe::{
        Amx, AmxArray, AmxBuf, AmxRef, AmxStr, Arg, Args, CallError, EventArg, Instance,
        LeaveReason, Plugin, Reply, ScriptId, ToArg, Value, log, scripts,
    };
    pub use crate::timer;
    pub use crate::work::Pool;
    pub use hoxorion_macros::{callback, hoxorion_plugin, native};
}

pub use safe::{Amx as SafeAmx, AmxArray, AmxBuf, AmxRef, AmxStr, Args, Plugin};

use core::ffi::{c_char, c_void};

/// This SDK's version, as plugins built with it report it (`hoxorion_plugin_info`).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[doc(hidden)]
pub const __VERSION_C: &str = concat!(env!("CARGO_PKG_VERSION"), "\0");

/// Contract version. The server refuses a plugin reporting a different value.
/// Bump on any breaking change to the types or entry points below.
pub const ABI_VERSION: u32 = 1;

// ── Core types ──────────────────────────────────────────────────────────────

/// A cell as it crosses the boundary: always 64 bits, whatever the script's width.
pub type Cell = i64;

/// Opaque handle to a loaded script (a gamemode or filterscript), owned by the server.
/// Plugins hold only the pointer, and only for the call it was handed to them in.
#[repr(C)]
pub struct Amx {
    _opaque: [u8; 0],
}

/// A native a plugin registers for scripts to call. `params[0]` is the argument COUNT;
/// `params[1..=count]` are the arguments, widened to 64 bits.
pub type NativeFn = extern "C" fn(amx: *mut Amx, params: *const Cell) -> Cell;

/// What a [`Value`] holds. Plain integers rather than a Rust enum, so C reads the same
/// numbers.
pub mod value_kind {
    /// An integer in `cell`.
    pub const CELL: u32 = 0;
    /// A float in `real`, encoded for the script's width by the server.
    pub const FLOAT: u32 = 1;
    /// A string: `data` points at `len` bytes of UTF-8 (no NUL needed).
    pub const STRING: u32 = 2;
    /// An array: `data` points at `len` cells.
    pub const ARRAY: u32 = 3;
    /// A by-reference integer: the script's value is written to the `Cell` at `data`.
    pub const OUT_CELL: u32 = 4;
    /// A by-reference float: written as an `f64` to `data`.
    pub const OUT_FLOAT: u32 = 5;
    /// A string the callee fills: `data` is a buffer of `len` bytes, which the script sees
    /// as `len` cells. Written back NUL-terminated and truncated on a character boundary.
    pub const OUT_STRING: u32 = 6;
    /// An array the callee fills: `data` points at `len` cells, written back.
    pub const OUT_ARRAY: u32 = 7;
}

/// One argument to a public or a native called from a plugin.
///
/// Strings and arrays are copied onto the script's heap for the call and released after
/// it, in reverse order; the `OUT_` kinds are read back into the plugin's memory first.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Value {
    /// One of [`value_kind`].
    pub kind: u32,
    /// Byte length of a string, cell count of an array, capacity of an output.
    pub len: u32,
    /// The integer, for [`value_kind::CELL`].
    pub cell: Cell,
    /// The float, for [`value_kind::FLOAT`].
    pub real: f64,
    /// The memory the other kinds point at.
    pub data: *mut c_void,
}

/// What [`HostApi::call_public`] and [`HostApi::call_native`] report.
pub mod call_status {
    /// The script ran it; the result is in `result`.
    pub const DONE: i32 = 1;
    /// The script has no such public, or the server no such native. Not an error.
    pub const MISSING: i32 = 0;
    /// It was there and failed: a bad argument, a full heap, a fault in the script.
    pub const FAILED: i32 = -1;
}

/// A task a plugin hands to the script thread. Runs once, with the `user` it was posted
/// with.
pub type PostFn = extern "C" fn(user: *mut c_void);

// ── Host API (server → plugin) ──────────────────────────────────────────────

/// Host functions, one type per [`HostApi`] field.
pub type RegisterNativeFn =
    extern "C" fn(amx: *mut Amx, name: *const c_char, func: NativeFn) -> bool;
pub type CallFn = extern "C" fn(
    amx: *mut Amx,
    name: *const c_char,
    args: *mut Value,
    count: u32,
    result: *mut Cell,
) -> i32;
pub type GetCellFn = extern "C" fn(amx: *mut Amx, addr: Cell, out: *mut Cell) -> bool;
pub type SetCellFn = extern "C" fn(amx: *mut Amx, addr: Cell, value: Cell) -> bool;
pub type GetStringFn = extern "C" fn(amx: *mut Amx, addr: Cell, buf: *mut c_char, cap: u32) -> i64;
pub type SetStringFn =
    extern "C" fn(amx: *mut Amx, addr: Cell, text: *const c_char, max: u32) -> bool;
pub type GetArrayFn = extern "C" fn(amx: *mut Amx, addr: Cell, out: *mut Cell, count: u32) -> bool;
pub type SetArrayFn =
    extern "C" fn(amx: *mut Amx, addr: Cell, values: *const Cell, count: u32) -> bool;
pub type CellBitsFn = extern "C" fn(amx: *mut Amx) -> u32;
pub type ScriptIdFn = extern "C" fn(amx: *mut Amx) -> i32;
pub type ScriptFn = extern "C" fn(id: i32) -> *mut Amx;
pub type ScriptCountFn = extern "C" fn() -> u32;
pub type PostTaskFn = extern "C" fn(run: PostFn, user: *mut c_void) -> bool;
/// [`HostApi::caller`].
pub type CallerFn = extern "C" fn(amx: *mut Amx, buf: *mut c_char, cap: u32) -> i64;
pub type PostAfterFn = extern "C" fn(delay_ms: u32, run: PostFn, user: *mut c_void) -> bool;
pub type LogFn = extern "C" fn(plugin: u32, level: u32, text: *const c_char);

/// The registers at a debug break ([`HostApi::add_debug_hook`]), widened to 64 bits.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Registers {
    /// The break, as an offset in the code: [`HostApi::locate`] names its line.
    pub cip: Cell,
    pub frm: Cell,
    pub stk: Cell,
    pub hea: Cell,
    pub pri: Cell,
    pub alt: Cell,
}

/// A debug hook: called at each line the script runs (a script compiled with `-d2` or
/// `-d3`), with the machine — lent for the call — and its registers. `false` stops the
/// script; the call into it fails.
pub type DebugHookFn =
    extern "C" fn(amx: *mut Amx, at: *const Registers, user: *mut c_void) -> bool;
/// [`HostApi::add_debug_hook`] and [`HostApi::remove_debug_hook`].
pub type DebugHookSetFn =
    extern "C" fn(amx: *mut Amx, hook: DebugHookFn, user: *mut c_void) -> bool;
/// [`HostApi::locate`].
pub type LocateFn = extern "C" fn(amx: *mut Amx, address: Cell, buf: *mut c_char, cap: u32) -> i64;

/// The table of host functions the server hands a plugin on load, as ABI-stable function
/// pointers.
///
/// Unless a field says otherwise, it may be called only on the script thread: from a native,
/// or from one of the plugin's entry points.
#[repr(C)]
pub struct HostApi {
    /// Equals [`ABI_VERSION`]; lets the plugin verify the host in turn.
    pub abi_version: u32,

    /// `size_of::<HostApi>()` as the HOST built it — how many bytes of this table exist. A
    /// field past [`HOST_API_BASE_SIZE`] may only be used when it lies inside `size`, which
    /// [`safe::Host`] checks for every field.
    pub size: u32,

    /// Registers native `name` on `amx`, dispatched to `func`. Returns success.
    pub register_native: RegisterNativeFn,

    /// Calls the script public `name` with `count` arguments. Returns a [`call_status`];
    /// the public's own result goes to `result` (which may be null).
    pub call_public: CallFn,

    /// Calls the native `name` as `amx` sees it — any native the server or a plugin gave
    /// that script — with `count` arguments. Returns a [`call_status`].
    pub call_native: CallFn,

    /// Reads one cell at `addr` (a script address, as a script passes it).
    pub get_cell: GetCellFn,

    /// Writes one cell at `addr`. A value that does not fit the script's cell is refused,
    /// never cut.
    pub set_cell: SetCellFn,

    /// Copies the string at `addr` into `buf` (`cap` bytes, NUL included) as UTF-8, cut on a
    /// character boundary. Returns the string's WHOLE length in bytes, so a caller whose
    /// buffer was too small knows how much to ask for; `-1` on failure. `buf` may be null
    /// with `cap` 0 to ask only the length.
    pub get_string: GetStringFn,

    /// Writes `text` as a string at `addr`, using at most `max` cells including the NUL.
    pub set_string: SetStringFn,

    /// Reads `count` cells starting at `addr` into `out`.
    pub get_array: GetArrayFn,

    /// Writes `count` cells from `values` starting at `addr`.
    pub set_array: SetArrayFn,

    /// The width of `amx`'s cells in bits: 32 or 64.
    pub cell_bits: CellBitsFn,

    /// The id of `amx`, stable for as long as that script is loaded; `-1` for a bad handle.
    pub script_id: ScriptIdFn,

    /// The script with id `id`, or null: when there is none, when it is running right now,
    /// or outside the plugin's entry points (tick, events, posted tasks).
    pub script: ScriptFn,

    /// How many ids [`HostApi::script`] may answer for: `0..count`. Some may be empty.
    pub script_count: ScriptCountFn,

    /// Queues `run(user)` to run on the script thread at the next tick. **Callable from any
    /// thread**: the way a plugin's own thread hands a result back. `false` if the server is
    /// shutting down, in which case `run` will not be called. Every task taken is run exactly
    /// once: one still queued when the server stops runs then, before the plugin unloads,
    /// with no script reachable — so whatever it owns is freed.
    pub post: PostTaskFn,

    /// Writes a line through the server's logger, under this plugin's name. `plugin` is the
    /// [`HostApi::plugin`] of the table this plugin was given; `level`: 0 error, 1 warn,
    /// 2 info, 3 debug. **Callable from any thread.**
    pub log: LogFn,

    /// [`HostApi::post`], run no sooner than `delay_ms` from now — at the first tick after
    /// it. **Callable from any thread.** The same rule holds: every task taken runs exactly
    /// once, and one still waiting when the server stops runs then.
    pub post_after: PostAfterFn,

    /// Who this table was given to. Each plugin gets a table of its own, with its own number
    /// here, which is how the server names a plugin's log lines — those from its own threads
    /// too. Pass it to [`HostApi::log`].
    pub plugin: u32,

    /// From inside a native: where the script called it, as lines joined by `\n` — the
    /// native, then the script's function, file and line, then each caller in turn (names and
    /// lines when the script was compiled with debug information, `-d3`). Copied into `cap`
    /// bytes at `buf`, NUL-terminated, cut on a character; returns the WHOLE length in bytes,
    /// 0 outside a native, -1 for a script that is not one. Script thread only.
    pub caller: CallerFn,

    /// Calls `hook` with `user` at every line `amx` runs, from now until removed — the base
    /// of a debugger, a profiler or a coverage tool. The same `hook` and `user` again replace
    /// it. Inside the hook, `caller` gives the call chain to the line. A script compiled
    /// without `-d2`/`-d3` has no lines to stop at. Remove it in `amx_unload` at the latest.
    /// Script thread only.
    pub add_debug_hook: DebugHookSetFn,
    /// Removes the hook added with this `hook` and `user`; `false` when there was none.
    pub remove_debug_hook: DebugHookSetFn,
    /// `function (file:line)` of a code offset (a [`Registers::cip`]), copied into `cap`
    /// bytes at `buf` as `caller` does; returns the WHOLE length, 0 for a script without
    /// debug information, -1 for a handle that is not one.
    pub locate: LocateFn,
    // ── Fields added later go HERE, at the end, never anywhere else. Each gets a line in
    //    the layout check below and in c/include/hoxorion/plugin.h.
}

/// The part of [`HostApi`] every host provides. A host whose `size` is smaller is refused.
pub const HOST_API_BASE_SIZE: usize =
    core::mem::offset_of!(HostApi, plugin) + core::mem::size_of::<u32>();

// The layout is a promise to every plugin already built — in Rust, C or C++ — so the
// compiler checks it: a field moved, removed or resized fails the build, on 32- and 64-bit
// alike. The same numbers are asserted in c/include/hoxorion/plugin.h.
const _: () = {
    use core::mem::{align_of, offset_of, size_of};
    const P: usize = size_of::<usize>();
    assert!(size_of::<Cell>() == 8);

    assert!(offset_of!(Value, kind) == 0);
    assert!(offset_of!(Value, len) == 4);
    assert!(offset_of!(Value, cell) == 8);
    assert!(offset_of!(Value, real) == 16);
    assert!(offset_of!(Value, data) == 24);
    assert!(size_of::<Value>() == 32);
    assert!(align_of::<Value>() == 8);

    assert!(offset_of!(HostApi, abi_version) == 0);
    assert!(offset_of!(HostApi, size) == 4);
    assert!(offset_of!(HostApi, register_native) == 8);
    assert!(offset_of!(HostApi, call_public) == 8 + P);
    assert!(offset_of!(HostApi, call_native) == 8 + 2 * P);
    assert!(offset_of!(HostApi, get_cell) == 8 + 3 * P);
    assert!(offset_of!(HostApi, set_cell) == 8 + 4 * P);
    assert!(offset_of!(HostApi, get_string) == 8 + 5 * P);
    assert!(offset_of!(HostApi, set_string) == 8 + 6 * P);
    assert!(offset_of!(HostApi, get_array) == 8 + 7 * P);
    assert!(offset_of!(HostApi, set_array) == 8 + 8 * P);
    assert!(offset_of!(HostApi, cell_bits) == 8 + 9 * P);
    assert!(offset_of!(HostApi, script_id) == 8 + 10 * P);
    assert!(offset_of!(HostApi, script) == 8 + 11 * P);
    assert!(offset_of!(HostApi, script_count) == 8 + 12 * P);
    assert!(offset_of!(HostApi, post) == 8 + 13 * P);
    assert!(offset_of!(HostApi, log) == 8 + 14 * P);
    assert!(offset_of!(HostApi, post_after) == 8 + 15 * P);
    assert!(offset_of!(HostApi, plugin) == 8 + 16 * P);
    assert!(HOST_API_BASE_SIZE == 8 + 16 * P + 4);
    // After `plugin`, at the pointer's alignment: 8 + 17 pointers on both widths.
    assert!(offset_of!(HostApi, caller) == (8 + 16 * P + 4).div_ceil(P) * P);
    assert!(offset_of!(HostApi, add_debug_hook) == offset_of!(HostApi, caller) + P);
    assert!(offset_of!(HostApi, remove_debug_hook) == offset_of!(HostApi, caller) + 2 * P);
    assert!(offset_of!(HostApi, locate) == offset_of!(HostApi, caller) + 3 * P);
    assert!(size_of::<HostApi>() == offset_of!(HostApi, caller) + 4 * P);
    assert!(size_of::<Registers>() == 48);
    assert!(offset_of!(Registers, alt) == 40);

    assert!(offset_of!(NativeInfo, args) == P);
    assert!(offset_of!(NativeInfo, params) == 2 * P);
    assert!(offset_of!(NativeInfo, doc) == 3 * P);
    assert!(size_of::<NativeInfo>() == 4 * P);
    assert!(offset_of!(PluginInfo, version) == P);
    assert!(offset_of!(PluginInfo, sdk_version) == 2 * P);
    assert!(offset_of!(PluginInfo, repository) == 3 * P);
    assert!(offset_of!(PluginInfo, authors) == 4 * P);
    assert!(size_of::<PluginInfo>() == 5 * P);
};

// ── Plugin exports (plugin → server) ────────────────────────────────────────

/// Reports the plugin's ABI version. Resolved and called BEFORE anything else.
pub type AbiVersionFn = unsafe extern "C" fn() -> u32;

/// Receives the [`HostApi`] pointer. `false` refuses the load.
pub type LoadFn = unsafe extern "C" fn(host: *const HostApi) -> bool;

/// Shutdown. Called in reverse load order.
pub type UnloadFn = unsafe extern "C" fn();

/// A script loaded (register natives here) or is about to unload.
pub type AmxHookFn = unsafe extern "C" fn(amx: *mut Amx);

/// Once per server tick, on the script thread, after posted tasks have run.
pub type TickFn = unsafe extern "C" fn();

/// A player finished joining, before the scripts hear of it.
pub type PlayerConnectFn = unsafe extern "C" fn(player: i32);

/// A player left, after the scripts have heard of it. `reason`: 0 timeout, 1 quit, 2 kick.
pub type PlayerDisconnectFn = unsafe extern "C" fn(player: i32, reason: i32);

/// Every callback the server raises on the scripts (`OnPlayerText`, `OnPlayerDeath`, …), with
/// the arguments the scripts get: integers as [`value_kind::CELL`], text as
/// [`value_kind::STRING`] (valid for the call only). Once per event, before the scripts hear
/// of it; it only observes, so what it does cannot change what the scripts are told.
pub type EventFn = unsafe extern "C" fn(name: *const c_char, args: *const Value, count: u32);

/// Asked before the scripts hear one of the callbacks a plugin may stop (`OnPlayerText`,
/// `OnPlayerCommandText`, `OnDialogResponse`), with the same arguments as [`EventFn`]. `false`
/// stops it, as a filterscript run before every other would: the scripts never hear it, a
/// chat line is not sent, a command counts as handled. Optional.
pub type FilterFn =
    unsafe extern "C" fn(name: *const c_char, args: *const Value, count: u32) -> bool;

/// Who the plugin is, for the server's banner when it loads and for bug reports. Every
/// field is a NUL-terminated string or null; all live as long as the plugin.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct PluginInfo {
    pub name: *const c_char,
    pub version: *const c_char,
    /// The SDK it was built with ([`VERSION`], or the C/C++ headers' `HX_SDK_VERSION`).
    pub sdk_version: *const c_char,
    pub repository: *const c_char,
    pub authors: *const c_char,
}

// SAFETY: the pointers are to static strings, never written.
unsafe impl Sync for PluginInfo {}

/// Who the plugin is ([`PluginInfo`]). Optional.
pub type InfoFn = unsafe extern "C" fn() -> *const PluginInfo;

/// The symbol names the server resolves. Only the first two are required.
pub mod symbols {
    /// Reports the plugin's [`ABI_VERSION`](super::ABI_VERSION).
    pub const ABI_VERSION: &str = "hoxorion_plugin_abi_version";
    /// Load: receives the [`HostApi`](super::HostApi) pointer.
    pub const LOAD: &str = "hoxorion_plugin_load";
    /// Unload.
    pub const UNLOAD: &str = "hoxorion_plugin_unload";
    /// A gamemode/filterscript loaded — register natives here.
    pub const AMX_LOAD: &str = "hoxorion_plugin_amx_load";
    /// That script unloaded.
    pub const AMX_UNLOAD: &str = "hoxorion_plugin_amx_unload";
    /// Every tick.
    pub const TICK: &str = "hoxorion_plugin_tick";
    /// A player joined.
    pub const PLAYER_CONNECT: &str = "hoxorion_plugin_player_connect";
    /// A player left.
    pub const PLAYER_DISCONNECT: &str = "hoxorion_plugin_player_disconnect";
    /// Any callback the server raises.
    pub const EVENT: &str = "hoxorion_plugin_event";
    /// May stop one of a few callbacks ([`FilterFn`](super::FilterFn)).
    pub const FILTER: &str = "hoxorion_plugin_filter";
    /// Who the plugin is ([`InfoFn`](super::InfoFn)).
    pub const INFO: &str = "hoxorion_plugin_info";
    /// What the natives are ([`NativesFn`](super::NativesFn)).
    pub const NATIVES: &str = "hoxorion_plugin_natives";
    /// The callbacks it calls on the scripts, the same way ([`NativesFn`](super::NativesFn)).
    pub const CALLBACKS: &str = "hoxorion_plugin_callbacks";
}

/// One native or callback, described: its name and one letter per argument — `i` a value,
/// `b` a bool, `f` a `Float:`, `s` a string, `B` a string written then its size, `a` an array
/// (then its length, for a native), `r` a reference. A null `args`: not described. `params`:
/// the argument names, comma-separated; `doc`: its documentation. Either may be null.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NativeInfo {
    pub name: *const c_char,
    pub args: *const c_char,
    pub params: *const c_char,
    pub doc: *const c_char,
}

/// What the plugin's natives are, for `hoxorion-server include` to write or check its Pawn
/// include. Optional. The array and its strings live as long as the plugin.
pub type NativesFn = unsafe extern "C" fn(count: *mut u32) -> *const NativeInfo;
