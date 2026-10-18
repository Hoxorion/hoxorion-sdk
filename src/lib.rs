// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors

//! Hoxorion plugin SDK — the plugin ↔ server contract.
//!
//! A plugin is a separately compiled `.so`/`.dll` loaded at runtime, so server
//! and plugin must share a **stable binary contract**. Rust has no stable ABI,
//! so the boundary is expressed in C-ABI terms (`extern "C"` + `#[repr(C)]`).
//! That is the *only* C here: **authors write pure Rust** and never see it — the
//! SDK's macros will generate the shims. There is no C SDK.
//!
//! Identity is by **registry package name + version** (the package manager is
//! the authority) plus [`ABI_VERSION`] — never self-assigned UUIDs, so plugins
//! can't silently collide. This SDK is Hoxorion-only.
//!
//! # Writing one
//!
//! Everything below is the raw contract and exists because Rust has no stable ABI. An
//! author never types any of it — see [`safe`] and [`prelude`], and
//! [`hoxorion_macros::hoxorion_plugin`] which generates the exports:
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
//! **Stable.** Everything crossing the boundary is `#[repr(C)]` or a primitive
//! (never a `repr(Rust)` type). [`HostApi`] evolves **append-only** — fields are
//! only ever added at the end, never reordered or removed — so a plugin built
//! against an older layout keeps working. The other direction holds too: the table
//! carries its own `size`, and a plugin built against a NEWER table checks it before
//! touching a field, so on an older server a newer function is simply absent rather
//! than a read past the end of the server's memory. Incompatible changes bump
//! [`ABI_VERSION`] and are rejected at load. Handles like [`Amx`] are **opaque**
//! and calls go through a **function table**, so the server's internals can
//! change freely without touching the ABI. Plain C function pointers, not C++
//! vtables — no mangling/layout fragility.
//!
//! **Safe.** The VM bounds-checks all AMX memory, so a script can't read/write
//! out of bounds (unlike the C AMX's UB). Every `extern "C"` shim **catches
//! panics** at the boundary, so a buggy plugin can't unwind into — or crash —
//! the server (elsewhere a plugin fault can take the whole server down; here it does
//! not). The `unsafe` lives only in the generated shims; **authors write safe
//! Rust**.
//!
//! **Controlled.** Identity is a **registry name + version**, not a self-chosen
//! UUID, so two plugins can't silently claim the same identity.

pub mod safe;

/// Everything a plugin author needs, in one import.
pub mod prelude {
    pub use crate::safe::{log, Amx, AmxBuf, AmxStr, Args, Plugin};
    pub use crate::Cell;
    pub use hoxorion_macros::hoxorion_plugin;
}

pub use safe::{Amx as SafeAmx, AmxBuf, AmxStr, Args, Plugin};

use core::ffi::c_char;

/// Contract version. The server refuses a plugin reporting a different value.
/// Bump on any breaking change to the types or entry points below.
pub const ABI_VERSION: u32 = 1;

// ── Core types ──────────────────────────────────────────────────────────────

/// A Pawn/AMX machine word (32-bit; 64-bit under `-C64`, handled once the VM
/// lands).
pub type Cell = i32;

/// Opaque handle to a loaded AMX (a gamemode or filterscript), owned by the
/// server's VM. Plugins hold only the pointer and act through [`HostApi`].
#[repr(C)]
pub struct Amx {
    _opaque: [u8; 0],
}

/// A native a plugin registers for scripts to call. `params[0]` is the argument
/// byte count; `params[1..]` are the arguments.
pub type NativeFn = extern "C" fn(amx: *mut Amx, params: *const Cell) -> Cell;

// ── Host API (server → plugin) ──────────────────────────────────────────────

/// Host functions, one type per [`HostApi`] field.
pub type RegisterNativeFn = extern "C" fn(amx: *mut Amx, name: *const c_char, func: NativeFn) -> bool;
pub type CallPublicFn = extern "C" fn(amx: *mut Amx, name: *const c_char, result: *mut Cell) -> bool;
pub type GetCellFn = extern "C" fn(amx: *mut Amx, addr: Cell, out: *mut Cell) -> bool;
pub type SetCellFn = extern "C" fn(amx: *mut Amx, addr: Cell, value: Cell) -> bool;
pub type GetStringFn = extern "C" fn(amx: *mut Amx, addr: Cell, buf: *mut c_char, len: u32) -> i32;
pub type SetStringFn = extern "C" fn(amx: *mut Amx, addr: Cell, text: *const c_char, max: u32) -> bool;
pub type LogFn = extern "C" fn(level: u32, text: *const c_char);

/// The table of host functions the server hands a plugin on load — the plugin's
/// window into the server, as ABI-stable function pointers. Typed argument
/// helpers and the player/vehicle/event API are added here as the VM and server
/// API are built.
#[repr(C)]
pub struct HostApi {
    /// Equals [`ABI_VERSION`]; lets the plugin verify the host in turn.
    pub abi_version: u32,

    /// `size_of::<HostApi>()` as the HOST built it — how many bytes of this table exist.
    ///
    /// The table grows by appending, so a plugin built against a newer SDK than the
    /// server's expects fields the server's table does not have. Reading one would read
    /// past the end of the server's memory. A field past [`HOST_API_BASE_SIZE`] may only be
    /// used when it lies inside `size` — which is what [`safe::Host`] checks for every
    /// field, so a plugin author never has to.
    pub size: u32,

    /// Registers native `name` on `amx`, dispatched to `func`. Returns success.
    pub register_native: RegisterNativeFn,

    /// Calls a script `public` (e.g. `OnPlayerConnect`); its result via `result`.
    pub call_public: CallPublicFn,

    /// Reads one cell at `addr` (an AMX data address, as a script passes it).
    pub get_cell: GetCellFn,

    /// Writes one cell at `addr`. This is how a native returns a value through a
    /// by-reference parameter (`&result` in Pawn).
    pub set_cell: SetCellFn,

    /// Copies the Pawn string at `addr` into `buf` as NUL-terminated UTF-8.
    ///
    /// Returns the number of bytes written excluding the terminator, or `-1` on failure.
    /// The server bounds-checks the read, so a script cannot make a plugin walk off the
    /// end of AMX memory — the class of bug that makes C plugins crash servers.
    pub get_string: GetStringFn,

    /// Writes `text` as a Pawn string at `addr`, using at most `max` cells INCLUDING the
    /// terminator. Truncates rather than overflowing.
    pub set_string: SetStringFn,

    /// Writes a line through the server's own logger, so plugin output lands in the
    /// server log with everything else instead of on a stdout nobody is reading.
    /// `level`: 0 error, 1 warn, 2 info, 3 debug.
    pub log: LogFn,
    // ── Fields added later go HERE, at the end, never anywhere else: a plugin built
    //    against the older table keeps working, and one built against the newer table
    //    finds out from `size` that this host does not have them. Each gets a line in
    //    the layout check below.
}

/// The part of [`HostApi`] every host provides: up to and including `log`. A host
/// whose `size` is smaller is refused at load.
pub const HOST_API_BASE_SIZE: usize = core::mem::offset_of!(HostApi, log) + core::mem::size_of::<LogFn>();

// The layout above is a promise to every plugin already built, so it is checked by the
// compiler rather than by a comment: a field moved, removed or resized fails the build, on
// 32- and 64-bit alike. A new field is appended with its own line here.
const _: () = {
    use core::mem::{offset_of, size_of};
    const P: usize = size_of::<usize>();
    assert!(size_of::<Cell>() == 4);
    assert!(offset_of!(HostApi, abi_version) == 0);
    assert!(offset_of!(HostApi, size) == 4);
    // The two u32 above fill 8 bytes, which is pointer-aligned on 32- and 64-bit alike.
    assert!(offset_of!(HostApi, register_native) == 8);
    assert!(offset_of!(HostApi, call_public) == 8 + P);
    assert!(offset_of!(HostApi, get_cell) == 8 + 2 * P);
    assert!(offset_of!(HostApi, set_cell) == 8 + 3 * P);
    assert!(offset_of!(HostApi, get_string) == 8 + 4 * P);
    assert!(offset_of!(HostApi, set_string) == 8 + 5 * P);
    assert!(offset_of!(HostApi, log) == 8 + 6 * P);
    assert!(HOST_API_BASE_SIZE == 8 + 7 * P);
    assert!(size_of::<HostApi>() == 8 + 7 * P);
};

// ── Plugin exports (plugin → server) ────────────────────────────────────────

/// The `extern "C"` symbols the server resolves in a plugin. Generated by
/// [`hoxorion_macros::hoxorion_plugin`], so authors write only safe Rust:
///
/// ```text
/// fn hoxorion_plugin_abi_version() -> u32
/// fn hoxorion_plugin_load(host: *const HostApi) -> bool
/// fn hoxorion_plugin_unload()
/// fn hoxorion_plugin_amx_load(amx: *mut Amx)
/// fn hoxorion_plugin_amx_unload(amx: *mut Amx)
/// ```

/// Reports the plugin's ABI version. Resolved and called BEFORE anything else — a
/// mismatch means the two sides disagree about what every other type here means.
pub type AbiVersionFn = unsafe extern "C" fn() -> u32;

/// Receives the [`HostApi`] pointer. `false` refuses the load, which the server reports
/// and moves on from.
pub type LoadFn = unsafe extern "C" fn(host: *const HostApi) -> bool;

/// Shutdown. Called in reverse load order.
pub type UnloadFn = unsafe extern "C" fn();

/// Called when a gamemode or filterscript is loaded or unloaded — where a plugin
/// registers its natives.
pub type AmxHookFn = unsafe extern "C" fn(amx: *mut Amx);

pub mod symbols {
    /// Reports the plugin's [`ABI_VERSION`](super::ABI_VERSION).
    pub const ABI_VERSION: &str = "hoxorion_plugin_abi_version";
    /// Load: receives the [`HostApi`](super::HostApi) pointer.
    pub const LOAD: &str = "hoxorion_plugin_load";
    /// Unload.
    pub const UNLOAD: &str = "hoxorion_plugin_unload";
    /// A gamemode/filterscript AMX loaded — register natives here.
    pub const AMX_LOAD: &str = "hoxorion_plugin_amx_load";
    /// That AMX unloaded.
    pub const AMX_UNLOAD: &str = "hoxorion_plugin_amx_unload";
}
