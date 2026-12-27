// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors

//! The part plugin authors actually write against.
//!
//! Everything in the crate root is the raw C contract. This module is the Rust face of it: a
//! plugin author writes safe Rust with ordinary types, and the `unsafe` lives here, once.
//!
//! # Why arguments go through the host
//!
//! A plugin cannot reach into a script's memory itself. Every access calls back into the
//! server, which bounds-checks it. That costs a function call and buys the guarantee that a
//! plugin cannot corrupt a script's memory, nor a script steer a plugin outside it.

use core::ffi::{CStr, c_char, c_void};
use core::mem::offset_of;
use core::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

use crate::{
    CallFn, CallerFn, Cell, CellBitsFn, GetArrayFn, GetCellFn, GetStringFn, HOST_API_BASE_SIZE,
    HostApi, LogFn, PostAfterFn, PostTaskFn, RegisterNativeFn, ScriptCountFn, ScriptFn, ScriptIdFn,
    SetArrayFn, SetCellFn, SetStringFn, call_status, value_kind,
};

/// Longest string this SDK will read out of a script in one go.
///
/// A ceiling, not a guess: a script controls the length, so an unbounded read is a script
/// deciding how much the plugin allocates.
pub const MAX_STRING: usize = 64 * 1024;

/// Longest array this SDK will read out of a script in one go, in cells — for the same
/// reason.
pub const MAX_ARRAY: usize = 64 * 1024;

/// What a string read tries first. Most strings a script passes fit, so most reads are one
/// call into the host and no allocation beyond the result.
const FIRST_READ: usize = 256;

/// The host table and how many bytes of it the host built, stored when the plugin loads.
///
/// A raw pointer and never a `&HostApi`: a plugin built against a newer SDK has a larger
/// `HostApi` than the server's table, and a reference promises all of it exists. Atomics
/// rather than a `static mut`, because [`scripts::post`] and [`log`] run on any thread.
static HOST: AtomicPtr<HostApi> = AtomicPtr::new(core::ptr::null_mut());
static HOST_SIZE: AtomicUsize = AtomicUsize::new(0);

static IDENTITY: std::sync::OnceLock<(&'static str, &'static str)> = std::sync::OnceLock::new();

/// Records who the plugin is: its crate name and version. Called by the generated load.
#[doc(hidden)]
pub fn set_identity(name: &'static str, version: &'static str) {
    let _ = IDENTITY.set((name, version));
}

/// The plugin's crate name and version, as `hoxorion_plugin!` recorded them at load;
/// `("plugin", "0")` before.
pub fn identity() -> (&'static str, &'static str) {
    IDENTITY.get().copied().unwrap_or(("plugin", "0"))
}

/// Lets what is still queued out before the plugin unloads: the lines for the plugin's
/// file, and bug reports (`sentry` feature). Called by the generated unload.
#[doc(hidden)]
pub fn before_unload() {
    log::stop_file();
    #[cfg(feature = "sentry")]
    crate::report::flush(core::time::Duration::from_secs(2));
}

/// Records the host table. Called by the generated plugin entry point — not by hand.
///
/// Refuses a table smaller than the base, which no honest host sends.
///
/// # Safety
/// `host` must be null or point to a table that outlives the plugin, whose first two
/// fields are `abi_version` and `size` — which is what the server promises by handing out
/// a `static`.
pub unsafe fn set_host(host: *const HostApi) -> bool {
    if host.is_null() {
        return false;
    }
    // SAFETY: the caller promises a live table; `size` sits in the leading 8 bytes that
    // every table has, and is read through a raw place, never a reference.
    let size = unsafe { core::ptr::addr_of!((*host).size).read() } as usize;
    if size < HOST_API_BASE_SIZE {
        return false;
    }
    HOST_SIZE.store(size, Ordering::Relaxed);
    HOST.store(host.cast_mut(), Ordering::Release);
    true
}

/// The host, or `None` before the plugin has loaded.
pub fn host() -> Option<Host> {
    let table = HOST.load(Ordering::Acquire);
    (!table.is_null()).then(|| Host {
        table,
        size: HOST_SIZE.load(Ordering::Relaxed),
    })
}

/// The server's function table, read one field at a time.
///
/// Every accessor answers `None` for a field this server's table does not have, so a plugin
/// built against a newer SDK degrades on an older server instead of reading past its end.
#[derive(Clone, Copy)]
pub struct Host {
    table: *const HostApi,
    size: usize,
}

macro_rules! host_fields {
    ($($name:ident: $ty:ty),* $(,)?) => {
        impl Host {
            $(
                pub fn $name(&self) -> Option<$ty> {
                    // SAFETY: the offset is that of the field of the same name, whose type
                    // is the one returned — checked below by the compiler.
                    unsafe { self.field(offset_of!(HostApi, $name)) }
                }
            )*
        }
        // Each accessor must return exactly its field's type; a field whose type changes
        // without its accessor stops this compiling.
        const _: () = { $( let _: fn(&HostApi) -> $ty = |h| h.$name; )* };
    };
}

host_fields! {
    register_native: RegisterNativeFn,
    call_public: CallFn,
    call_native: CallFn,
    get_cell: GetCellFn,
    set_cell: SetCellFn,
    get_string: GetStringFn,
    set_string: SetStringFn,
    get_array: GetArrayFn,
    set_array: SetArrayFn,
    cell_bits: CellBitsFn,
    script_id: ScriptIdFn,
    script: ScriptFn,
    script_count: ScriptCountFn,
    post: PostTaskFn,
    log: LogFn,
    post_after: PostAfterFn,
    plugin: u32,
    caller: CallerFn,
    add_debug_hook: crate::DebugHookSetFn,
    remove_debug_hook: crate::DebugHookSetFn,
    locate: crate::LocateFn,
}

impl Host {
    /// The field at `offset`, if the host's table reaches past it.
    ///
    /// # Safety
    /// `offset` must be a field of `HostApi` whose type is `T`.
    unsafe fn field<T: Copy>(&self, offset: usize) -> Option<T> {
        if offset + core::mem::size_of::<T>() > self.size {
            return None;
        }
        // SAFETY: `table` came from `set_host`, which the server gave a table that lives as
        // long as the plugin; the field ends inside the `size` bytes the host built, is
        // never written after the hand-over, and the caller guarantees it is a `T`.
        Some(unsafe { self.table.cast::<u8>().add(offset).cast::<T>().read() })
    }
}

// ── Scripts ────────────────────────────────────────────────────────────────

/// A loaded script, as a plugin sees it: an opaque handle plus what the host offers on it.
///
/// Deliberately not `Clone`, `Send` or storable: a handle is valid only for the call that
/// produced it. Keep a [`ScriptId`] instead and get the script back with [`scripts::with`].
pub struct Amx {
    raw: *mut crate::Amx,
}

type HookBox = Box<dyn FnMut(&Amx, &crate::Registers) -> bool>;

/// A debug hook added with [`Amx::add_debug_hook`]; give it back to
/// [`Amx::remove_debug_hook`]. Dropped without that, the hook keeps running.
#[derive(Debug)]
#[must_use = "a hook not kept can never be removed"]
pub struct DebugHook {
    user: *mut core::ffi::c_void,
    /// The function given to the server, kept to give back the SAME pointer: two mentions
    /// of one function are not promised the same address, and the server knows a hook by it.
    hook: crate::DebugHookFn,
}

// SAFETY: the token is a key, never dereferenced by its holder; it may be kept in a static
// (behind a lock) and is given back on the script thread, where every host call is made.
unsafe impl Send for DebugHook {}

extern "C" fn debug_trampoline(
    amx: *mut crate::Amx,
    at: *const crate::Registers,
    user: *mut core::ffi::c_void,
) -> bool {
    if at.is_null() || user.is_null() {
        return true;
    }
    catch_logged("a debug hook", || {
        // SAFETY: `user` is the box `add_debug_hook` made, alive until removed; the server
        // calls one hook at a time on the script thread, and `at` lives for the call.
        let hook = unsafe { &mut *user.cast::<HookBox>() };
        let amx = unsafe { Amx::from_raw(amx) };
        hook(&amx, unsafe { &*at })
    })
    .unwrap_or(true)
}

/// Why a call into a script or a native did not produce a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallError {
    /// The host is not there (before load) or too old to offer the call.
    Unavailable,
    /// A name with a NUL in it, or more arguments than the boundary carries.
    BadArgument,
    /// The script or native ran and failed — a fault, a full heap, a refused argument.
    Failed,
}

impl Amx {
    /// Wraps a raw handle.
    ///
    /// # Safety
    /// `raw` must be a handle the server passed in, used only within that call.
    pub unsafe fn from_raw(raw: *mut crate::Amx) -> Self {
        Self { raw }
    }

    pub fn as_raw(&self) -> *mut crate::Amx {
        self.raw
    }

    /// This script's id, to find it again later with [`scripts::with`].
    pub fn id(&self) -> Option<ScriptId> {
        let id = host()?.script_id()?(self.raw);
        (id >= 0).then_some(ScriptId(id))
    }

    /// The width of this script's cells in bits: 32 or 64.
    pub fn cell_bits(&self) -> u32 {
        host()
            .and_then(|h| h.cell_bits())
            .map_or(32, |cell_bits| cell_bits(self.raw))
    }

    /// `value` encoded as this script keeps a float in a cell: an `f32`'s bits in a 32-bit
    /// script, an `f64`'s in a 64-bit one. Return this from a native whose Pawn result is
    /// `Float:`.
    pub fn float_cell(&self, value: f64) -> Cell {
        float_to_cell(value, self.cell_bits())
    }

    /// A cell holding a float, decoded the way this script encoded it.
    pub fn cell_float(&self, cell: Cell) -> f64 {
        cell_to_float(cell, self.cell_bits())
    }

    /// Reads one cell at a script address.
    pub fn get_cell(&self, addr: Cell) -> Option<Cell> {
        let get_cell = host()?.get_cell()?;
        let mut out = 0;
        get_cell(self.raw, addr, &mut out).then_some(out)
    }

    /// Writes one cell — how a native returns through a by-reference parameter.
    pub fn set_cell(&self, addr: Cell, value: Cell) -> bool {
        host()
            .and_then(|h| h.set_cell())
            .is_some_and(|set_cell| set_cell(self.raw, addr, value))
    }

    /// From inside a native: where the script called it — the native, then the script's
    /// function, file and line, then each caller in turn. Names and lines need the script
    /// compiled with debug information (`-d3`); without it, code offsets. Empty outside a
    /// native, or with a server older than this call.
    ///
    /// What a plugin's error message wants: `"Hello_Greet: bad name, in native Hello_Greet,
    /// called at OnPlayerCommand (mode.pwn:120)"` points at the line to fix.
    pub fn caller(&self) -> Vec<String> {
        let Some(caller) = host().and_then(|h| h.caller()) else {
            return Vec::new();
        };
        let mut buf = vec![0u8; FIRST_READ];
        let whole = caller(
            self.raw,
            buf.as_mut_ptr().cast::<c_char>(),
            FIRST_READ as u32,
        );
        let Ok(whole) = usize::try_from(whole) else {
            return Vec::new();
        };
        if whole >= FIRST_READ {
            if whole >= MAX_STRING {
                return Vec::new();
            }
            buf = vec![0u8; whole + 1];
            let again = caller(
                self.raw,
                buf.as_mut_ptr().cast::<c_char>(),
                buf.len() as u32,
            );
            if usize::try_from(again).ok() != Some(whole) {
                return Vec::new();
            }
        }
        buf.truncate(whole);
        String::from_utf8_lossy(&buf)
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// `function (file:line)` of a code offset — the [`Registers::cip`](crate::Registers) a
    /// debug hook gets. `None` without debug information, or on a server without `locate`.
    pub fn locate(&self, cip: Cell) -> Option<String> {
        let locate = host()?.locate()?;
        let mut buf = vec![0u8; FIRST_READ];
        let whole = usize::try_from(locate(
            self.raw,
            cip,
            buf.as_mut_ptr().cast(),
            FIRST_READ as u32,
        ))
        .ok()?;
        if whole == 0 {
            return None;
        }
        if whole >= FIRST_READ {
            buf = vec![0u8; whole.min(MAX_STRING) + 1];
            locate(self.raw, cip, buf.as_mut_ptr().cast(), buf.len() as u32);
        }
        buf.truncate(whole.min(buf.len() - 1));
        Some(String::from_utf8_lossy(&buf).into_owned())
    }

    /// Calls `hook` at every line this script runs, until [`Amx::remove_debug_hook`] — the
    /// base of a debugger, a profiler or a coverage tool. `hook` gets the script, lent for the
    /// call (its [`caller`](Amx::caller) is the chain to the line, [`locate`](Amx::locate)
    /// names it), and the registers; `false` stops the script. A script compiled without
    /// `-d2`/`-d3` has no lines. A panic in `hook` is caught and logged, and the script goes
    /// on. `None` on a server without debug hooks.
    pub fn add_debug_hook(
        &self,
        hook: impl FnMut(&Amx, &crate::Registers) -> bool + 'static,
    ) -> Option<DebugHook> {
        let add = host()?.add_debug_hook()?;
        let boxed: Box<HookBox> = Box::new(Box::new(hook));
        let user = Box::into_raw(boxed).cast::<core::ffi::c_void>();
        let trampoline: crate::DebugHookFn = debug_trampoline;
        if add(self.raw, trampoline, user) {
            Some(DebugHook {
                user,
                hook: trampoline,
            })
        } else {
            // SAFETY: refused, so never handed out: ours again.
            drop(unsafe { Box::from_raw(user.cast::<HookBox>()) });
            None
        }
    }

    /// Removes a hook [`Amx::add_debug_hook`] gave, and frees it. `false` when the server no
    /// longer had it (the script is not the one it was added to).
    pub fn remove_debug_hook(&self, hook: DebugHook) -> bool {
        let Some(remove) = host().and_then(|h| h.remove_debug_hook()) else {
            return false;
        };
        if remove(self.raw, hook.hook, hook.user) {
            // SAFETY: the server no longer calls it; the box is ours.
            drop(unsafe { Box::from_raw(hook.user.cast::<HookBox>()) });
            true
        } else {
            // Still possibly in use somewhere: leaked rather than freed under it.
            false
        }
    }

    /// Reads the string at `addr`.
    ///
    /// The host reports the whole length, so a string longer than the first try is read a
    /// second time into a buffer of exactly its size, never into a fixed 64 KB one.
    pub fn get_string(&self, addr: Cell) -> Option<String> {
        let get_string = host()?.get_string()?;
        let mut buf = vec![0u8; FIRST_READ];
        let whole = get_string(
            self.raw,
            addr,
            buf.as_mut_ptr().cast::<c_char>(),
            FIRST_READ as u32,
        );
        let whole = usize::try_from(whole).ok()?;
        if whole >= FIRST_READ {
            if whole >= MAX_STRING {
                return None;
            }
            buf = vec![0u8; whole + 1];
            let again = get_string(
                self.raw,
                addr,
                buf.as_mut_ptr().cast::<c_char>(),
                buf.len() as u32,
            );
            if usize::try_from(again).ok()? != whole {
                return None;
            }
        }
        buf.truncate(whole);
        String::from_utf8(buf).ok()
    }

    /// Writes `text` at `addr`, using at most `max` cells including the terminator.
    pub fn set_string(&self, addr: Cell, text: &str, max: usize) -> bool {
        let Some(set_string) = host().and_then(|h| h.set_string()) else {
            return false;
        };
        // A NUL inside the text would cut the string at a point the author did not choose,
        // so it is refused rather than silently shortening it.
        let Ok(c) = std::ffi::CString::new(text) else {
            return false;
        };
        set_string(
            self.raw,
            addr,
            c.as_ptr(),
            u32::try_from(max).unwrap_or(u32::MAX),
        )
    }

    /// Reads `count` cells starting at `addr`.
    pub fn get_array(&self, addr: Cell, count: usize) -> Option<Vec<Cell>> {
        if count > MAX_ARRAY {
            return None;
        }
        let get_array = host()?.get_array()?;
        let mut out = vec![0; count];
        get_array(self.raw, addr, out.as_mut_ptr(), count as u32).then_some(out)
    }

    /// Writes `values` starting at `addr`.
    pub fn set_array(&self, addr: Cell, values: &[Cell]) -> bool {
        let Ok(count) = u32::try_from(values.len()) else {
            return false;
        };
        host()
            .and_then(|h| h.set_array())
            .is_some_and(|set_array| set_array(self.raw, addr, values.as_ptr(), count))
    }

    /// Calls the public `name` in this script with `args`.
    ///
    /// `Ok(None)` when the script does not define it — not an error: no script defines every
    /// callback a plugin might look for.
    pub fn call_public(
        &self,
        name: &str,
        args: &mut [Value<'_>],
    ) -> Result<Option<Cell>, CallError> {
        let call = host()
            .and_then(|h| h.call_public())
            .ok_or(CallError::Unavailable)?;
        self.call(call, name, args)
    }

    /// Calls the native `name` as this script sees it — any native the server or a plugin
    /// gave the script — with `args`. The whole server API is reachable this way, and every
    /// call is checked exactly as a script's own call would be.
    ///
    /// `Ok(None)` when there is no such native.
    pub fn call_native(
        &self,
        name: &str,
        args: &mut [Value<'_>],
    ) -> Result<Option<Cell>, CallError> {
        let call = host()
            .and_then(|h| h.call_native())
            .ok_or(CallError::Unavailable)?;
        self.call(call, name, args)
    }

    fn call(
        &self,
        call: CallFn,
        name: &str,
        args: &mut [Value<'_>],
    ) -> Result<Option<Cell>, CallError> {
        let name = std::ffi::CString::new(name).map_err(|_| CallError::BadArgument)?;
        let count = u32::try_from(args.len()).map_err(|_| CallError::BadArgument)?;
        // Output strings need a byte buffer for the host to fill; it is kept alive here
        // until the call returns, then turned back into the author's `String`.
        let mut buffers: Vec<Vec<u8>> = args
            .iter()
            .map(|a| match a {
                Value::OutStr(_, cap) => vec![0u8; (*cap).max(1)],
                _ => Vec::new(),
            })
            .collect();
        let mut raw: Vec<crate::Value> = args
            .iter_mut()
            .zip(buffers.iter_mut())
            .map(|(a, buf)| a.lay_out(buf))
            .collect();
        let mut result = 0;
        let status = call(
            self.raw,
            name.as_ptr(),
            raw.as_mut_ptr(),
            count,
            &mut result,
        );
        for (a, buf) in args.iter_mut().zip(&buffers) {
            if let Value::OutStr(text, _) = a {
                let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
                **text = String::from_utf8_lossy(&buf[..end]).into_owned();
            }
        }
        match status {
            call_status::DONE => Ok(Some(result)),
            call_status::MISSING => Ok(None),
            _ => Err(CallError::Failed),
        }
    }
}

/// `value` as a cell of `bits` holds a float.
pub fn float_to_cell(value: f64, bits: u32) -> Cell {
    if bits == 64 {
        value.to_bits() as Cell
    } else {
        Cell::from((value as f32).to_bits() as i32)
    }
}

/// A cell of `bits` holding a float, decoded.
///
/// Pawn keeps a float in a cell by its BITS, so this reinterprets rather than converts:
/// a conversion would read `1.5` as `1069547520`.
pub fn cell_to_float(cell: Cell, bits: u32) -> f64 {
    if bits == 64 {
        f64::from_bits(cell as u64)
    } else {
        f64::from(f32::from_bits(cell as u32))
    }
}

/// One argument to [`Amx::call_public`] or [`Amx::call_native`].
///
/// The `Out` kinds are by-reference: the callee writes them and they are read back when the
/// call returns.
pub enum Value<'a> {
    Int(Cell),
    Float(f64),
    Str(&'a str),
    Array(&'a [Cell]),
    OutInt(&'a mut Cell),
    OutFloat(&'a mut f64),
    /// A string the callee fills, holding at most this many cells (NUL included) — what a
    /// script would pass as `sizeof(buffer)`.
    OutStr(&'a mut String, usize),
    OutArray(&'a mut [Cell]),
}

impl Value<'_> {
    fn lay_out(&mut self, buffer: &mut [u8]) -> crate::Value {
        let mut raw = crate::Value {
            kind: value_kind::CELL,
            len: 0,
            cell: 0,
            real: 0.0,
            data: core::ptr::null_mut(),
        };
        let len = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        match self {
            Value::Int(v) => raw.cell = *v,
            Value::Float(v) => {
                raw.kind = value_kind::FLOAT;
                raw.real = *v;
            }
            Value::Str(s) => {
                raw.kind = value_kind::STRING;
                raw.len = len(s.len());
                raw.data = s.as_ptr().cast_mut().cast::<c_void>();
            }
            Value::Array(a) => {
                raw.kind = value_kind::ARRAY;
                raw.len = len(a.len());
                raw.data = a.as_ptr().cast_mut().cast::<c_void>();
            }
            Value::OutInt(v) => {
                raw.kind = value_kind::OUT_CELL;
                raw.data = core::ptr::from_mut::<Cell>(v).cast::<c_void>();
            }
            Value::OutFloat(v) => {
                raw.kind = value_kind::OUT_FLOAT;
                raw.data = core::ptr::from_mut::<f64>(v).cast::<c_void>();
            }
            Value::OutStr(_, _) => {
                raw.kind = value_kind::OUT_STRING;
                raw.len = len(buffer.len());
                raw.data = buffer.as_mut_ptr().cast::<c_void>();
            }
            Value::OutArray(a) => {
                raw.kind = value_kind::OUT_ARRAY;
                raw.len = len(a.len());
                raw.data = a.as_mut_ptr().cast::<c_void>();
            }
        }
        raw
    }
}

/// Which script, kept across calls. Stays valid for as long as that script is loaded; a
/// script that unloads leaves its id empty, never handed to another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScriptId(pub i32);

/// One argument a [`Reply`] carries: owned, so it can cross to another thread and back.
#[derive(Debug, Clone, PartialEq)]
pub enum Arg {
    Int(Cell),
    Float(f64),
    Str(String),
    Array(Vec<Cell>),
}

impl From<Cell> for Arg {
    fn from(v: Cell) -> Self {
        Arg::Int(v)
    }
}
impl From<i32> for Arg {
    fn from(v: i32) -> Self {
        Arg::Int(Cell::from(v))
    }
}
impl From<bool> for Arg {
    fn from(v: bool) -> Self {
        Arg::Int(Cell::from(v))
    }
}
impl From<f64> for Arg {
    fn from(v: f64) -> Self {
        Arg::Float(v)
    }
}
impl From<f32> for Arg {
    fn from(v: f32) -> Self {
        Arg::Float(f64::from(v))
    }
}
impl From<String> for Arg {
    fn from(v: String) -> Self {
        Arg::Str(v)
    }
}
impl From<&str> for Arg {
    fn from(v: &str) -> Self {
        Arg::Str(v.to_owned())
    }
}
impl From<Vec<Cell>> for Arg {
    fn from(v: Vec<Cell>) -> Self {
        Arg::Array(v)
    }
}

/// The script that called a native, and a public of it to call later, from any thread: the
/// answer to work a native started and a thread of the plugin finishes.
///
/// ```ignore
/// #[native("Query_Run")]
/// fn query(amx: &Amx, sql: AmxStr) -> bool {
///     let Some(reply) = amx.reply("OnQueryDone") else { return false };
///     POOL.run(move || {
///         let rows = run_query(sql.as_str());
///         reply.send(vec![rows.into()]);
///     })
///     .is_ok()
/// }
/// ```
///
/// The public runs on the script thread at the next tick. A script that unloaded in the
/// meantime is not called, and the reply is dropped.
#[derive(Debug, Clone)]
pub struct Reply {
    script: ScriptId,
    public: String,
}

impl Reply {
    /// The script the reply goes to.
    pub fn script(&self) -> ScriptId {
        self.script
    }

    /// The public it calls.
    pub fn public(&self) -> &str {
        &self.public
    }

    /// Calls the public with `args` at the next tick. Callable from any thread.
    ///
    /// `false` if the server takes no tasks (shutting down); nothing is called then.
    pub fn send(self, args: Vec<Arg>) -> bool {
        scripts::post(move || {
            let Reply { script, public } = self;
            let called = scripts::with(script, |amx| {
                let mut values: Vec<Value<'_>> = args
                    .iter()
                    .map(|a| match a {
                        Arg::Int(v) => Value::Int(*v),
                        Arg::Float(v) => Value::Float(*v),
                        Arg::Str(v) => Value::Str(v),
                        Arg::Array(v) => Value::Array(v),
                    })
                    .collect();
                if let Err(e) = amx.call_public(&public, &mut values) {
                    log::warn(&format!("the reply to {public} could not be called: {e:?}"));
                }
            });
            if called.is_none() {
                log::debug(&format!("the reply to {public} found its script gone"));
            }
        })
    }

    /// Runs `f` with the script at the next tick, for a reply that does more than one call.
    /// Callable from any thread. `false` if the server takes no tasks; `f` is not run, and
    /// is not run either when the script unloaded in the meantime.
    pub fn send_with(self, f: impl FnOnce(&Amx) + Send + 'static) -> bool {
        let script = self.script;
        scripts::post(move || {
            scripts::with(script, f);
        })
    }
}

impl Amx {
    /// A [`Reply`] to this script's public `public`, to call later from any thread. `None`
    /// when the script cannot be named (a handle past its call).
    pub fn reply(&self, public: &str) -> Option<Reply> {
        Some(Reply {
            script: self.id()?,
            public: public.to_owned(),
        })
    }
}

// ── Slow natives ───────────────────────────────────────────────────────────

/// Past this many microseconds a native is reported as slow; 0 reports none.
static SLOW_NATIVE_MICROS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(u64::MAX);

/// How long a native may hold the script thread before it is reported as slow: while it
/// runs, every script and every player waits. `None` stops the reports. The default is
/// 50 ms, or `HOXORION_PLUGIN_SLOW_NATIVE_MS` (0 turns them off). A native is reported at
/// most once a minute.
pub fn set_slow_native(limit: Option<core::time::Duration>) {
    let micros = limit.map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX - 1));
    SLOW_NATIVE_MICROS.store(micros, std::sync::atomic::Ordering::Relaxed);
}

fn slow_native_micros() -> u64 {
    use std::sync::atomic::Ordering;
    let set = SLOW_NATIVE_MICROS.load(Ordering::Relaxed);
    if set != u64::MAX {
        return set;
    }
    let from_env = std::env::var("HOXORION_PLUGIN_SLOW_NATIVE_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map_or(50_000, |ms| ms.saturating_mul(1000));
    SLOW_NATIVE_MICROS.store(from_env, Ordering::Relaxed);
    from_env
}

/// Times the native `name` until the guard drops, and reports it when it was slow. Used by
/// the shims `hoxorion_plugin!` writes.
#[doc(hidden)]
pub fn time_native(name: &'static str) -> impl Drop {
    struct Timed(&'static str, std::time::Instant);
    impl Drop for Timed {
        fn drop(&mut self) {
            let limit = slow_native_micros();
            let took = self.1.elapsed();
            if limit == 0 || took.as_micros() < u128::from(limit) {
                return;
            }
            let mut text = format!(
                "native {} held the script thread for {} ms; slow work belongs on a thread \
                 of the plugin's own (work::Pool)",
                self.0,
                took.as_millis()
            );
            let at = script_location();
            if !at.is_empty() {
                text.push_str(" — ");
                text.push_str(&at.join(", "));
            }
            log::throttled(
                log::Level::Warn,
                self.0,
                core::time::Duration::from_secs(60),
                &text,
            );
        }
    }
    Timed(name, std::time::Instant::now())
}

/// Reaching scripts outside a native, and handing work back to the script thread.
pub mod scripts {
    use super::{Amx, ScriptId, host};
    use core::ffi::c_void;

    /// Runs `f` with the script `id`, if it is loaded and reachable now.
    ///
    /// Scripts are reachable from the plugin's entry points — [`Plugin::on_tick`], the
    /// player events and tasks given to [`post`] — and not while that same script is
    /// already running.
    ///
    /// [`Plugin::on_tick`]: super::Plugin::on_tick
    pub fn with<R>(id: ScriptId, f: impl FnOnce(&Amx) -> R) -> Option<R> {
        let raw = host()?.script()?(id.0);
        if raw.is_null() {
            return None;
        }
        // SAFETY: the host handed this handle out for the duration of this call, and `f`
        // cannot keep the `&Amx` past it.
        let amx = unsafe { Amx::from_raw(raw) };
        Some(f(&amx))
    }

    /// Runs `f` with every script reachable now: the gamemode and each filterscript.
    pub fn each(mut f: impl FnMut(&Amx)) {
        let Some(count) = host().and_then(|h| h.script_count()) else {
            return;
        };
        for id in 0..count() {
            let Ok(id) = i32::try_from(id) else { return };
            with(ScriptId(id), &mut f);
        }
    }

    /// Runs `task` on the script thread at the next tick. Callable from any thread: this is
    /// how work done on a plugin's own thread reaches the scripts.
    ///
    /// `false` if the server is not taking tasks (not loaded yet, or shutting down); the
    /// task is then dropped without running.
    pub fn post(task: impl FnOnce() + Send + 'static) -> bool {
        let Some(post) = host().and_then(|h| h.post()) else {
            return false;
        };
        hand_over(task, |user| post(run, user))
    }

    /// [`post`], run no sooner than `delay` from now — at the first tick after it. Callable
    /// from any thread. A delay past `u32::MAX` milliseconds (49 days) is held to that.
    pub fn post_after(delay: core::time::Duration, task: impl FnOnce() + Send + 'static) -> bool {
        let Some(post_after) = host().and_then(|h| h.post_after()) else {
            return false;
        };
        let ms = u32::try_from(delay.as_millis()).unwrap_or(u32::MAX);
        hand_over(task, |user| post_after(ms, run, user))
    }

    /// Boxes `task` for the host, and takes it back when the host refuses it.
    fn hand_over(
        task: impl FnOnce() + Send + 'static,
        give: impl FnOnce(*mut c_void) -> bool,
    ) -> bool {
        let boxed: Box<Box<dyn FnOnce() + Send>> = Box::new(Box::new(task));
        let user = Box::into_raw(boxed).cast::<c_void>();
        if give(user) {
            return true;
        }
        // Refused: it will never run, so it is reclaimed here instead of leaking.
        // SAFETY: `user` came from `Box::into_raw` above and the host did not take it.
        drop(unsafe { Box::from_raw(user.cast::<Box<dyn FnOnce() + Send>>()) });
        false
    }

    extern "C" fn run(user: *mut c_void) {
        // SAFETY: only `post` hands this function out, always with a pointer from
        // `Box::into_raw`, and the host calls it exactly once.
        let task = unsafe { Box::from_raw(user.cast::<Box<dyn FnOnce() + Send>>()) };
        // A panic must not unwind into the server's tick.
        let _ = super::catch_logged("a posted task", task);
    }
}

// ── Panics at the boundary ─────────────────────────────────────────────────

/// Runs `f`; on a panic, its message instead of an unwind.
///
/// Unwinding into the server's frames aborts the process, so every entry point runs its body
/// through here. A bare `catch_unwind` is not enough: it hands back the panic's payload, and
/// dropping that runs arbitrary `Drop` code — a payload whose `Drop` panics in turn (a
/// `std::panic::panic_any` with such a type) unwinds out of the very frame meant to stop it.
///
/// # Errors
/// The panic's message (`"(a panic with no message)"` when it carried none).
pub fn catch<R>(f: impl FnOnce() -> R) -> Result<R, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|payload| {
        let message = payload
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "(a panic with no message)".to_owned());
        dispose(payload);
        message
    })
}

thread_local! {
    /// The script handle of the native running on this thread, for what reports a failure
    /// without being handed it: a panic's message, a bug report.
    static IN_NATIVE: core::cell::Cell<*mut crate::Amx> = const { core::cell::Cell::new(core::ptr::null_mut()) };
}

/// Marks a native as running with `raw` until the guard drops. Used by the shims
/// `hoxorion_plugin!` writes.
#[doc(hidden)]
pub fn enter_native(raw: *mut crate::Amx) -> impl Drop {
    struct Leave(*mut crate::Amx);
    impl Drop for Leave {
        fn drop(&mut self) {
            IN_NATIVE.with(|n| n.set(self.0));
        }
    }
    Leave(IN_NATIVE.with(|n| n.replace(raw)))
}

/// Where the script called the native running now (`file:line` of each frame), empty
/// outside a native or without debug information.
pub fn script_location() -> Vec<String> {
    let raw = IN_NATIVE.with(core::cell::Cell::get);
    if raw.is_null() {
        return Vec::new();
    }
    // SAFETY: set by the shim for the duration of the native, whose handle it is.
    unsafe { Amx::from_raw(raw) }.caller()
}

/// The text of a native's panic, with where the script called it.
#[doc(hidden)]
pub fn native_panic_text(native: &str, message: &str) -> String {
    let mut text = format!("native {native} panicked, so it returned 0: {message}");
    let at = script_location();
    if !at.is_empty() {
        text.push_str(" — ");
        text.push_str(&at.join(", "));
    }
    text
}

/// A native's argument at `position` (counted from 1) was missing or unreadable: logged with
/// where the script called it, since the script, not the plugin, has the line to fix. Used
/// by the shims `hoxorion_plugin!` writes; the native then returns 0.
pub fn missing_argument(amx: &Amx, native: &str, position: usize) {
    let mut text = format!("{native}: argument {position} is missing or could not be read");
    let at = amx.caller();
    if !at.is_empty() {
        text.push_str(" — ");
        text.push_str(&at.join(", "));
    }
    log::error(&text);
}

/// [`catch`], with a panic logged under `what` (the entry point it happened in).
pub fn catch_logged<R>(what: &str, f: impl FnOnce() -> R) -> Option<R> {
    catch(f)
        .map_err(|message| log::error(&format!("{what} panicked: {message}")))
        .ok()
}

/// Drops a panic payload without letting a panic in its `Drop` escape. One that panics
/// again is leaked: a few bytes lost beat a server gone.
fn dispose(payload: Box<dyn std::any::Any + Send>) {
    if let Err(again) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload))) {
        std::mem::forget(again);
    }
}

// ── Native arguments ───────────────────────────────────────────────────────

/// A string argument, already read out of the script.
///
/// Owned rather than borrowed: the bytes live in the SCRIPT's memory, and a borrow of them
/// would be a reference into a machine the plugin does not control the lifetime of.
pub struct AmxStr(String);

impl AmxStr {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }
}

impl core::ops::Deref for AmxStr {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl core::fmt::Display for AmxStr {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&self.0)
    }
}

/// An output buffer a script passed in, for a native to write a string back into.
///
/// Carries the address AND the size the script declared, so writing cannot overflow what
/// the script actually allocated.
pub struct AmxBuf {
    addr: Cell,
    raw: *mut crate::Amx,
    max: usize,
}

impl AmxBuf {
    /// Writes `text`, truncating to what the script's buffer can hold.
    pub fn write(&self, text: &str) -> bool {
        Amx { raw: self.raw }.set_string(self.addr, text, self.max)
    }

    /// How many cells the script said the buffer holds.
    pub fn capacity(&self) -> usize {
        self.max
    }
}

/// A by-reference argument (`&value` in Pawn): read it, write it back.
pub struct AmxRef {
    addr: Cell,
    raw: *mut crate::Amx,
}

impl AmxRef {
    pub fn get(&self) -> Option<Cell> {
        Amx { raw: self.raw }.get_cell(self.addr)
    }

    pub fn set(&self, value: Cell) -> bool {
        Amx { raw: self.raw }.set_cell(self.addr, value)
    }

    /// Reads it as a `Float:`.
    pub fn get_float(&self) -> Option<f64> {
        let amx = Amx { raw: self.raw };
        Some(amx.cell_float(amx.get_cell(self.addr)?))
    }

    /// Writes it as a `Float:`.
    pub fn set_float(&self, value: f64) -> bool {
        let amx = Amx { raw: self.raw };
        amx.set_cell(self.addr, amx.float_cell(value))
    }
}

/// An array argument and the size the script declared for it — Pawn's own convention,
/// `native F(const values[], size = sizeof(values))`.
pub struct AmxArray {
    addr: Cell,
    raw: *mut crate::Amx,
    len: usize,
}

impl AmxArray {
    /// How many cells the script said it holds.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Reads all of it.
    pub fn get(&self) -> Option<Vec<Cell>> {
        Amx { raw: self.raw }.get_array(self.addr, self.len)
    }

    /// Writes `values` from the start; refused if they do not fit.
    pub fn set(&self, values: &[Cell]) -> bool {
        values.len() <= self.len && Amx { raw: self.raw }.set_array(self.addr, values)
    }
}

/// Reads a native's arguments in signature order.
///
/// The params block is `[count, arg, arg, …]`, every cell widened to 64 bits by the server.
pub struct Args<'a> {
    amx: &'a Amx,
    params: *const Cell,
    count: usize,
    next: usize,
}

impl<'a> Args<'a> {
    /// # Safety
    /// `params` must be the pointer the server passed to the native.
    pub unsafe fn new(amx: &'a Amx, params: *const Cell) -> Self {
        let count = if params.is_null() {
            0
        } else {
            // A negative count yields no arguments rather than a wild read: the plugin then
            // fails its own argument checks, far better than reading what follows in memory.
            usize::try_from(unsafe { *params }).unwrap_or(0)
        };
        Self {
            amx,
            params,
            count,
            next: 0,
        }
    }

    /// How many arguments the script passed.
    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The raw cell at `index`, if the script passed that many.
    pub fn cell(&self, index: usize) -> Option<Cell> {
        if index >= self.count || self.params.is_null() {
            return None;
        }
        // +1 because params[0] is the count, not an argument.
        Some(unsafe { *self.params.add(index + 1) })
    }

    fn take(&mut self) -> Option<Cell> {
        let v = self.cell(self.next)?;
        self.next += 1;
        Some(v)
    }

    /// The next argument as an integer.
    pub fn next_int(&mut self) -> Option<Cell> {
        self.take()
    }

    /// The next argument as a 32-bit integer, refused if it does not fit.
    pub fn next_i32(&mut self) -> Option<i32> {
        i32::try_from(self.take()?).ok()
    }

    /// The next argument as a boolean: anything but 0 is true, as in Pawn.
    pub fn next_bool(&mut self) -> Option<bool> {
        Some(self.take()? != 0)
    }

    /// The next argument as a `Float:`, decoded for the script's width.
    pub fn next_f64(&mut self) -> Option<f64> {
        let cell = self.take()?;
        Some(self.amx.cell_float(cell))
    }

    /// The next argument as a `Float:`, in single precision.
    pub fn next_float(&mut self) -> Option<f32> {
        Some(self.next_f64()? as f32)
    }

    /// The next argument as a string, read out of the script.
    pub fn next_string(&mut self) -> Option<AmxStr> {
        let addr = self.take()?;
        self.amx.get_string(addr).map(AmxStr)
    }

    /// The next argument as an output buffer, sized by the argument AFTER it.
    pub fn next_buffer(&mut self) -> Option<AmxBuf> {
        let addr = self.take()?;
        let max = usize::try_from(self.take().unwrap_or(0)).unwrap_or(0);
        Some(AmxBuf {
            addr,
            raw: self.amx.raw,
            max,
        })
    }

    /// The next argument as an array, sized by the argument AFTER it.
    pub fn next_array(&mut self) -> Option<AmxArray> {
        let addr = self.take()?;
        let len = usize::try_from(self.take().unwrap_or(0))
            .unwrap_or(0)
            .min(MAX_ARRAY);
        Some(AmxArray {
            addr,
            raw: self.amx.raw,
            len,
        })
    }

    /// The next argument as a by-reference value.
    pub fn next_ref(&mut self) -> Option<AmxRef> {
        let addr = self.take()?;
        Some(AmxRef {
            addr,
            raw: self.amx.raw,
        })
    }
}

/// The table behind `hoxorion_plugin_natives`, built once from `HOXORION_NATIVES`: the
/// strings it points into are kept alongside, for the life of the plugin.
pub struct NativeTable {
    _strings: Vec<std::ffi::CString>,
    infos: Vec<crate::NativeInfo>,
}

// SAFETY: the pointers point into `_strings`, owned by the same value and never changed.
unsafe impl Send for NativeTable {}
unsafe impl Sync for NativeTable {}

impl NativeTable {
    pub fn new(natives: &[crate::include::Native]) -> Self {
        let mut strings = Vec::new();
        let mut infos = Vec::new();
        for n in natives {
            let name = std::ffi::CString::new(n.name).unwrap_or_default();
            let letters: Vec<u8> = n.args.iter().map(|k| k.letter()).collect();
            let args = std::ffi::CString::new(letters).unwrap_or_default();
            let params = std::ffi::CString::new(n.params.join(",")).unwrap_or_default();
            let doc = std::ffi::CString::new(n.doc.replace('\0', "")).unwrap_or_default();
            infos.push(crate::NativeInfo {
                name: name.as_ptr(),
                args: args.as_ptr(),
                params: params.as_ptr(),
                doc: doc.as_ptr(),
            });
            strings.extend([name, args, params, doc]);
        }
        Self {
            _strings: strings,
            infos,
        }
    }

    /// For the export: the array, its length written to `count`.
    ///
    /// # Safety
    /// `count` is null or writable.
    pub unsafe fn export(&self, count: *mut u32) -> *const crate::NativeInfo {
        if !count.is_null() {
            unsafe { *count = u32::try_from(self.infos.len()).unwrap_or(0) };
        }
        self.infos.as_ptr()
    }
}

// ── Typed callbacks ────────────────────────────────────────────────────────

/// A type a callback (`#[callback]`) passes to the script: how it is laid out, and how the
/// `forward` declares it.
pub trait ToArg {
    /// What the argument is in the `forward`.
    const KIND: crate::include::ArgKind;
    /// As a value for [`Amx::call_public`].
    fn to_value(&self) -> Value<'_>;
}

macro_rules! to_arg_int {
    ($($t:ty),*) => {$(
        impl ToArg for $t {
            const KIND: crate::include::ArgKind = crate::include::ArgKind::Int;
            fn to_value(&self) -> Value<'_> {
                Value::Int(*self as Cell)
            }
        }
    )*};
}
to_arg_int!(i8, i16, i32, i64, u8, u16, u32);

impl ToArg for bool {
    const KIND: crate::include::ArgKind = crate::include::ArgKind::Bool;
    fn to_value(&self) -> Value<'_> {
        Value::Int(Cell::from(*self))
    }
}

impl ToArg for f32 {
    const KIND: crate::include::ArgKind = crate::include::ArgKind::Float;
    fn to_value(&self) -> Value<'_> {
        Value::Float(f64::from(*self))
    }
}

impl ToArg for f64 {
    const KIND: crate::include::ArgKind = crate::include::ArgKind::Float;
    fn to_value(&self) -> Value<'_> {
        Value::Float(*self)
    }
}

impl ToArg for &str {
    const KIND: crate::include::ArgKind = crate::include::ArgKind::Str;
    fn to_value(&self) -> Value<'_> {
        Value::Str(self)
    }
}

impl ToArg for String {
    const KIND: crate::include::ArgKind = crate::include::ArgKind::Str;
    fn to_value(&self) -> Value<'_> {
        Value::Str(self)
    }
}

impl ToArg for &[Cell] {
    const KIND: crate::include::ArgKind = crate::include::ArgKind::Array;
    fn to_value(&self) -> Value<'_> {
        Value::Array(self)
    }
}

impl ToArg for Vec<Cell> {
    const KIND: crate::include::ArgKind = crate::include::ArgKind::Array;
    fn to_value(&self) -> Value<'_> {
        Value::Array(self)
    }
}

/// Calls the callback `name` with `args` on every script reachable now — what
/// `#[callback]`'s `_all` function does. The result of each script that has it, in order.
pub fn call_everywhere(name: &str, args: &mut [Value<'_>]) -> Vec<Cell> {
    let mut out = Vec::new();
    scripts::each(|amx| {
        if let Ok(Some(v)) = amx.call_public(name, args) {
            out.push(v);
        }
    });
    out
}

// ── Typed natives ──────────────────────────────────────────────────────────

/// A type a native can take as an argument: how it is read, and how it is declared in Pawn.
/// `#[native]` reads each argument of the function through this.
pub trait FromArg: Sized {
    /// What the argument is in the plugin's include.
    const KIND: crate::include::ArgKind;
    /// The next argument as `Self`; `None` when it is missing or cannot be read.
    fn read(args: &mut Args<'_>) -> Option<Self>;
}

macro_rules! from_arg {
    ($($ty:ty => $kind:ident, $read:ident;)*) => {$(
        impl FromArg for $ty {
            const KIND: crate::include::ArgKind = crate::include::ArgKind::$kind;
            fn read(args: &mut Args<'_>) -> Option<Self> {
                args.$read()
            }
        }
    )*};
}

from_arg! {
    Cell => Int, next_int;
    i32 => Int, next_i32;
    bool => Bool, next_bool;
    f32 => Float, next_float;
    f64 => Float, next_f64;
    AmxStr => Str, next_string;
    AmxBuf => Buf, next_buffer;
    AmxArray => Array, next_array;
    AmxRef => Ref, next_ref;
}

/// What a native can return: turned into the cell the script gets back.
///
/// A float becomes a `Float:` of the script's width; `()` is 1 (done); a `Result`'s `Err` is
/// logged with where the script called the native, and the script gets 0.
pub trait IntoReturn {
    fn into_cell(self, amx: &Amx, native: &str) -> Cell;
}

impl IntoReturn for Cell {
    fn into_cell(self, _: &Amx, _: &str) -> Cell {
        self
    }
}

impl IntoReturn for i32 {
    fn into_cell(self, _: &Amx, _: &str) -> Cell {
        Cell::from(self)
    }
}

impl IntoReturn for u32 {
    fn into_cell(self, _: &Amx, _: &str) -> Cell {
        Cell::from(self)
    }
}

/// A count or a length; one past what a cell holds (never, in practice) is the largest cell.
impl IntoReturn for usize {
    fn into_cell(self, _: &Amx, _: &str) -> Cell {
        Cell::try_from(self).unwrap_or(Cell::MAX)
    }
}

impl IntoReturn for bool {
    fn into_cell(self, _: &Amx, _: &str) -> Cell {
        Cell::from(self)
    }
}

impl IntoReturn for f32 {
    fn into_cell(self, amx: &Amx, _: &str) -> Cell {
        amx.float_cell(f64::from(self))
    }
}

impl IntoReturn for f64 {
    fn into_cell(self, amx: &Amx, _: &str) -> Cell {
        amx.float_cell(self)
    }
}

impl IntoReturn for () {
    fn into_cell(self, _: &Amx, _: &str) -> Cell {
        1
    }
}

impl<T: IntoReturn, E: core::fmt::Display> IntoReturn for Result<T, E> {
    fn into_cell(self, amx: &Amx, native: &str) -> Cell {
        match self {
            Ok(v) => v.into_cell(amx, native),
            Err(e) => {
                let mut text = format!("{native}: {e}");
                let at = amx.caller();
                if !at.is_empty() {
                    text.push_str(" — ");
                    text.push_str(&at.join(", "));
                }
                log::error(&text);
                0
            }
        }
    }
}

/// Log lines through the server's logger. Callable from any thread.
pub mod log {
    use super::{CStr, host};

    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// How much a plugin says: each level includes the ones above it.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    #[repr(u32)]
    pub enum Level {
        Error = 0,
        Warn = 1,
        Info = 2,
        Debug = 3,
    }

    static LEVEL: AtomicU32 = AtomicU32::new(Level::Debug as u32);
    /// The plugin's file, set by [`to_file`].
    static FILE: Mutex<Option<crate::log_file::FileQueue>> = Mutex::new(None);
    /// Other places lines go, added by [`add_sink`].
    static SINKS: Mutex<Vec<(u64, Box<dyn Sink>)>> = Mutex::new(Vec::new());
    static NEXT_SINK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

    /// Somewhere a plugin's lines go besides the server's log: a socket, a database, a
    /// channel to a thread of its own. Called for every line at the plugin's level, from the
    /// thread that logged it, one line at a time.
    pub trait Sink: Send {
        /// Takes one line. An error stops this sink, said once in the server's log.
        ///
        /// # Errors
        /// The line could not be taken.
        fn write(&mut self, record: &crate::log_file::Record<'_>) -> std::io::Result<()>;

        /// What it is, for the message when it stops.
        fn name(&self) -> String {
            "a log sink".to_owned()
        }
    }

    /// Which sink [`add_sink`] added, to remove it.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct SinkId(u64);

    /// From now on, only lines at `level` or above. Any thread, any time — a plugin can
    /// hand its scripts a native for it. The server's own `[logs] level` filters after.
    pub fn set_level(level: Level) {
        LEVEL.store(level as u32, Ordering::Relaxed);
    }

    pub fn level() -> Level {
        match LEVEL.load(Ordering::Relaxed) {
            0 => Level::Error,
            1 => Level::Warn,
            2 => Level::Info,
            _ => Level::Debug,
        }
    }

    /// The variable [`apply_env`] reads.
    pub const ENV: &str = "HOXORION_PLUGIN_LOG";

    /// Sets the level from `HOXORION_PLUGIN_LOG`, so an operator turns a plugin's debug lines
    /// on without rebuilding it: `hello=debug,mysql=warn`, with `*=info` for every plugin not
    /// named. Names are compared without case. Called at load with the plugin's crate name;
    /// a value that is not a level is said in the log and changes nothing.
    pub fn apply_env(plugin: &str) {
        if let Ok(value) = std::env::var(ENV) {
            match level_in(&value, plugin) {
                Some(Ok(level)) => set_level(level),
                Some(Err(bad)) => warn(&format!(
                    "{ENV}: `{bad}` is not a level (error, warn, info, debug); unchanged"
                )),
                None => {}
            }
        }
    }

    /// The level `value` gives `plugin`: its own entry, else `*`. `Err` with the bad word.
    fn level_in<'a>(value: &'a str, plugin: &str) -> Option<Result<Level, &'a str>> {
        let mut any = None;
        for entry in value.split(',').map(str::trim).filter(|e| !e.is_empty()) {
            let (name, level) = entry.split_once('=').unwrap_or(("*", entry));
            let parsed = match level.trim().to_ascii_lowercase().as_str() {
                "error" => Ok(Level::Error),
                "warn" | "warning" => Ok(Level::Warn),
                "info" => Ok(Level::Info),
                "debug" | "trace" => Ok(Level::Debug),
                _ => Err(level.trim()),
            };
            let name = name.trim();
            if name.eq_ignore_ascii_case(plugin) {
                return Some(parsed);
            }
            if name == "*" {
                any = Some(parsed);
            }
        }
        any
    }

    #[cfg(test)]
    #[test]
    fn the_environment_names_a_level_per_plugin() {
        assert_eq!(
            level_in("hello=debug,*=warn", "Hello"),
            Some(Ok(Level::Debug))
        );
        assert_eq!(
            level_in("hello=debug,*=warn", "mysql"),
            Some(Ok(Level::Warn))
        );
        assert_eq!(level_in("info", "any"), Some(Ok(Level::Info)));
        assert_eq!(level_in("mysql=debug", "hello"), None);
        assert_eq!(level_in("hello=loud", "hello"), Some(Err("loud")));
    }

    /// Also writes every line to a file of the plugin's own (see [`crate::log_file`]),
    /// replacing the one before. The file is written on a thread of its own: logging only
    /// queues the line, so the disk never holds up the thread that logged.
    ///
    /// # Errors
    /// The file could not be created or opened, or its thread not started; nothing changes
    /// then.
    pub fn to_file(config: crate::log_file::LogFile) -> std::io::Result<()> {
        let queue = crate::log_file::FileQueue::start(config)?;
        // The one before finishes its lines outside the lock.
        let before = lock(&FILE).replace(queue);
        drop(before);
        Ok(())
    }

    /// Stops writing the plugin's file, once the lines already logged are in it.
    pub fn stop_file() {
        let file = lock(&FILE).take();
        drop(file);
    }

    /// Waits until every line logged so far is in the plugin's file. Nothing to wait for
    /// without one. The SDK calls it at unload; a plugin calls it before reading its own file.
    pub fn flush() {
        if let Some(file) = lock(&FILE).as_ref() {
            file.flush();
        }
    }

    /// Said by the file's thread when the file stops being written.
    pub(crate) fn stopped(note: &str) {
        to_host(0, note);
    }

    /// Also hands every line to `sink`.
    pub fn add_sink(sink: impl Sink + 'static) -> SinkId {
        let id = NEXT_SINK.fetch_add(1, Ordering::Relaxed);
        lock(&SINKS).push((id, Box::new(sink)));
        SinkId(id)
    }

    /// Stops handing lines to that sink; `false` if it was not there (or stopped already).
    pub fn remove_sink(id: SinkId) -> bool {
        let mut sinks = lock(&SINKS);
        let before = sinks.len();
        sinks.retain(|(i, _)| *i != id.0);
        sinks.len() != before
    }

    fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn write(level: u32, text: &str) {
        if level > LEVEL.load(Ordering::Relaxed) {
            return;
        }
        let record = crate::log_file::Record {
            level: match level {
                0 => Level::Error,
                1 => Level::Warn,
                2 => Level::Info,
                _ => Level::Debug,
            },
            text,
            time: std::time::SystemTime::now(),
        };
        let mut stopped = Vec::new();
        {
            // Only queued here; a file that stopped said why from its own thread.
            let mut file = lock(&FILE);
            if file
                .as_ref()
                .is_some_and(|f| !f.send(record.level, text, record.time))
            {
                *file = None;
            }
        }
        {
            let mut sinks = lock(&SINKS);
            sinks.retain_mut(|(_, sink)| match sink.write(&record) {
                Ok(()) => true,
                Err(e) => {
                    stopped.push(format!("{} stopped being written: {e}", sink.name()));
                    false
                }
            });
        }
        for note in stopped {
            to_host(0, &note);
        }
        to_host(level, text);
    }

    fn to_host(level: u32, text: &str) {
        let Some(h) = host() else {
            return;
        };
        let Some(log) = h.log() else {
            return;
        };
        // A NUL in the middle would cut the line; replaced rather than dropped, so a log
        // call never silently produces nothing.
        let cleaned = text.replace('\0', "?");
        let Ok(c) = std::ffi::CString::new(cleaned) else {
            return;
        };
        // The table's own number, so the server writes the line under this plugin's name.
        log(h.plugin().unwrap_or(u32::MAX), level, c.as_ptr());
    }

    /// Keys [`throttled`] remembers at most; past it, the oldest are forgotten.
    const THROTTLE_KEYS: usize = 1024;

    /// When each key last wrote a line, and how many lines it held back since.
    static THROTTLED: Mutex<Option<std::collections::HashMap<String, (std::time::Instant, u64)>>> =
        Mutex::new(None);

    /// Writes `text` at `level`, at most once per `every` for the same `key`; the lines in
    /// between are counted, and the next one written says how many were held back. For what
    /// can repeat at every tick (a lost connection, a full queue) without flooding the log.
    ///
    /// ```ignore
    /// log::throttled(Level::Warn, "db", Duration::from_secs(30), "the database is unreachable");
    /// ```
    pub fn throttled(level: Level, key: &str, every: core::time::Duration, text: &str) {
        if level as u32 > LEVEL.load(Ordering::Relaxed) {
            return;
        }
        let now = std::time::Instant::now();
        let held = {
            let mut map = lock(&THROTTLED);
            let map = map.get_or_insert_with(std::collections::HashMap::new);
            match map.get_mut(key) {
                Some((last, held)) if now.duration_since(*last) < every => {
                    *held += 1;
                    return;
                }
                Some((last, held)) => {
                    *last = now;
                    std::mem::take(held)
                }
                None => {
                    if map.len() >= THROTTLE_KEYS
                        && let Some(oldest) = map
                            .iter()
                            .min_by_key(|(_, (last, _))| *last)
                            .map(|(k, _)| k.clone())
                    {
                        map.remove(&oldest);
                    }
                    map.insert(key.to_owned(), (now, 0));
                    0
                }
            }
        };
        if held == 0 {
            write(level as u32, text);
        } else {
            write(
                level as u32,
                &format!("{text} ({held} more like it held back)"),
            );
        }
    }

    pub fn error(text: &str) {
        write(0, text);
    }
    pub fn warn(text: &str) {
        write(1, text);
    }
    pub fn info(text: &str) {
        write(2, text);
    }
    pub fn debug(text: &str) {
        write(3, text);
    }

    /// With the `log` feature: routes the `log` crate here. Called at load by the code
    /// `hoxorion_plugin!` writes; without the feature, nothing. A plugin that set a logger of
    /// its own first keeps it.
    pub fn install_bridge() {
        #[cfg(feature = "log")]
        {
            struct Bridge;
            impl ::log::Log for Bridge {
                fn enabled(&self, _: &::log::Metadata<'_>) -> bool {
                    true
                }
                fn log(&self, record: &::log::Record<'_>) {
                    let text = format!("{}: {}", record.target(), record.args());
                    write(
                        match record.level() {
                            ::log::Level::Error => 0,
                            ::log::Level::Warn => 1,
                            ::log::Level::Info => 2,
                            ::log::Level::Debug | ::log::Level::Trace => 3,
                        },
                        &text,
                    );
                }
                fn flush(&self) {}
            }
            static BRIDGE: Bridge = Bridge;
            if ::log::set_logger(&BRIDGE).is_ok() {
                ::log::set_max_level(::log::LevelFilter::Debug);
            }
        }
    }

    /// Reads a C string the host handed back.
    ///
    /// # Safety
    ///
    /// `s` is null or points to a NUL-terminated string that stays valid for the call.
    pub unsafe fn from_c(s: *const core::ffi::c_char) -> Option<String> {
        if s.is_null() {
            return None;
        }
        // SAFETY: not null, and the caller guarantees the rest.
        unsafe { CStr::from_ptr(s) }
            .to_str()
            .ok()
            .map(str::to_owned)
    }
}

/// Why a player left, as [`Plugin::on_player_disconnect`] hears it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaveReason {
    Timeout,
    Quit,
    Kicked,
}

impl LeaveReason {
    /// From the number the ABI carries; anything unknown reads as a timeout, the reason that
    /// claims least.
    pub fn from_code(code: i32) -> Self {
        match code {
            1 => Self::Quit,
            2 => Self::Kicked,
            _ => Self::Timeout,
        }
    }
}

/// What a plugin implements.
///
/// Every method has a default, so the smallest useful plugin is a struct and one native.
pub trait Plugin: Sized {
    /// Builds the plugin. Runs once, when the server loads it.
    fn new() -> Self;

    /// After the plugin is registered and the host API is available.
    fn on_load(&mut self) {}

    /// Before the server stops.
    fn on_unload(&mut self) {}

    /// A gamemode or filterscript was loaded. Natives declared through the macro are
    /// already registered by the time this runs.
    fn on_script_load(&mut self, _amx: &Amx) {}

    /// That script is going away.
    fn on_script_unload(&mut self, _amx: &Amx) {}

    /// Once per server tick, on the script thread, after the tasks given to
    /// [`scripts::post`] have run. Scripts are reachable here through [`scripts::with`].
    fn on_tick(&mut self) {}

    /// A player finished joining; the scripts hear of it right after.
    fn on_player_connect(&mut self, _player: i32) {}

    /// A player left; the scripts have already heard of it.
    fn on_player_disconnect(&mut self, _player: i32, _reason: LeaveReason) {}

    /// Any callback the server raises on the scripts (`OnPlayerText`, `OnPlayerDeath`, …),
    /// with the arguments they get, just before they get it. Only observes: nothing done
    /// here changes what the scripts are told.
    fn on_event(&mut self, _name: &str, _args: &[EventArg<'_>]) {}

    /// Asked before the scripts hear `OnPlayerText`, `OnPlayerCommandText` or
    /// `OnDialogResponse`; `false` stops it, as a filterscript run before every other would —
    /// the scripts never hear it, a chat line is not sent, a command counts as handled. Only
    /// those: what the gamemode must always know (a player joining, leaving) reaches it.
    /// A plugin that stopped an event does not hear it in `on_event` either.
    fn allow_event(&mut self, _name: &str, _args: &[EventArg<'_>]) -> bool {
        true
    }
}

/// The plugin's one instance, reachable from anywhere on the script thread — from a native,
/// or from a task another thread posted. `hoxorion_plugin!` implements it for the plugin type.
///
/// ```ignore
/// #[native("Counter_Add")]
/// fn add(by: i32) -> i64 {
///     Counter::with(|c| { c.total += i64::from(by); c.total }).unwrap_or(0)
/// }
///
/// // On a thread of the plugin's own: the result reaches the state on the script thread.
/// std::thread::spawn(|| {
///     let found = slow_query();
///     Counter::post_with(move |c| c.cache = found);
/// });
/// ```
pub trait Instance: Plugin + Send + 'static {
    #[doc(hidden)]
    fn __slot() -> &'static std::sync::Mutex<Option<Self>>;

    /// Runs `f` with the plugin. `None` before it loaded, after it unloaded, or when called
    /// from inside one of its own entry points (`on_event`, `on_tick`, …), which already have
    /// `&mut self`: that call is skipped and said in the log rather than deadlocking.
    fn with<R>(f: impl FnOnce(&mut Self) -> R) -> Option<R> {
        let mut guard = lock_plugin(Self::__slot())?;
        guard.as_mut().map(f)
    }

    /// Runs `task` with the plugin on the script thread at the next tick. Callable from any
    /// thread. `false` if the server is not taking tasks.
    fn post_with(task: impl FnOnce(&mut Self) + Send + 'static) -> bool {
        scripts::post(move || {
            Self::with(task);
        })
    }

    /// [`post_with`](Self::post_with), no sooner than `delay` from now.
    fn post_with_after(
        delay: core::time::Duration,
        task: impl FnOnce(&mut Self) + Send + 'static,
    ) -> bool {
        scripts::post_after(delay, move || {
            Self::with(task);
        })
    }
}

/// One argument of an event, as [`Plugin::on_event`] gets it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EventArg<'a> {
    Int(Cell),
    Text(&'a str),
}

impl EventArg<'_> {
    /// The integer, if this is one.
    pub fn int(&self) -> Option<Cell> {
        match self {
            EventArg::Int(v) => Some(*v),
            EventArg::Text(_) => None,
        }
    }

    /// The text, if this is some.
    pub fn text(&self) -> Option<&str> {
        match self {
            EventArg::Text(t) => Some(t),
            EventArg::Int(_) => None,
        }
    }
}

/// Reads an event's arguments as the host passed them. Called by the generated entry
/// point — not by hand. A kind it does not know, or text that is not UTF-8, reads as an
/// empty text rather than a guess.
///
/// # Safety
/// `args` points at `count` values that stay valid for the call, their text where `data`
/// says.
pub unsafe fn event_args<'a>(args: *const crate::Value, count: u32) -> Vec<EventArg<'a>> {
    if args.is_null() || count == 0 {
        return Vec::new();
    }
    // SAFETY: the host promises `count` values at `args`.
    let raw = unsafe { core::slice::from_raw_parts(args, count as usize) };
    raw.iter()
        .map(|v| match v.kind {
            value_kind::CELL => EventArg::Int(v.cell),
            value_kind::STRING if !v.data.is_null() => {
                // SAFETY: a STRING value points at `len` bytes, valid for the call.
                let bytes =
                    unsafe { core::slice::from_raw_parts(v.data.cast::<u8>(), v.len as usize) };
                EventArg::Text(core::str::from_utf8(bytes).unwrap_or(""))
            }
            _ => EventArg::Text(""),
        })
        .collect()
}

std::thread_local! {
    /// Whether this thread is inside one of the plugin's entry points right now.
    static INSIDE: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

/// The plugin, held for one of its entry points. Lets go of the lock, and of the mark that
/// this thread is inside, when dropped.
pub struct PluginGuard<'a, T> {
    guard: std::sync::MutexGuard<'a, T>,
}

impl<T> core::ops::Deref for PluginGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> core::ops::DerefMut for PluginGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

impl<T> Drop for PluginGuard<'_, T> {
    fn drop(&mut self) {
        INSIDE.with(|inside| inside.set(false));
    }
}

/// The plugin's own lock, for one of its entry points. Called by the generated code.
///
/// The one call that must not wait is a re-entry: an event raised while this same thread is
/// still inside another of the plugin's entry points (its tick calling into a script that
/// makes the server raise one). Waiting there would be waiting on itself forever, so that
/// call is skipped and said in the log. Any other thread simply waits its turn.
///
/// A panic inside an entry point poisons the mutex, and every call after would otherwise
/// fail in silence: the plugin stops for good with nothing said. The lock is taken back,
/// the panic said in the log, and the plugin carries on with its state as the panic left
/// it — its to recover from, and the lesser harm.
pub fn lock_plugin<T>(mutex: &std::sync::Mutex<T>) -> Option<PluginGuard<'_, T>> {
    if INSIDE.with(core::cell::Cell::get) {
        log::warn(
            "the plugin was called again while still busy on this thread; that call was skipped",
        );
        return None;
    }
    let guard = match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            mutex.clear_poison();
            log::warn(
                "the plugin panicked earlier while busy; carrying on with its state as it was left",
            );
            poisoned.into_inner()
        }
    };
    INSIDE.with(|inside| inside.set(true));
    Some(PluginGuard { guard })
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_sink_hears_lines_until_it_fails_or_is_removed() {
        use std::sync::{Arc, Mutex};
        struct Collect(Arc<Mutex<Vec<String>>>, bool);
        impl log::Sink for Collect {
            fn write(&mut self, r: &crate::log_file::Record<'_>) -> std::io::Result<()> {
                if self.1 && r.text.contains("sink-test-fail") {
                    return Err(std::io::Error::other("full"));
                }
                self.0
                    .lock()
                    .unwrap()
                    .push(format!("{} {}", r.level.name(), r.text));
                Ok(())
            }
        }
        let seen = Arc::new(Mutex::new(Vec::new()));
        let id = log::add_sink(Collect(seen.clone(), false));
        let failing = log::add_sink(Collect(Arc::new(Mutex::new(Vec::new())), true));
        log::warn("sink-test one");
        log::warn("sink-test-fail");
        assert!(
            !log::remove_sink(failing),
            "a sink that failed is gone already"
        );
        assert!(log::remove_sink(id));
        log::warn("sink-test after");
        let ours: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.contains("sink-test"))
            .cloned()
            .collect();
        assert_eq!(ours, ["WARN sink-test one", "WARN sink-test-fail"]);
    }
    #[test]
    fn a_panic_is_caught_with_its_message() {
        assert_eq!(super::catch(|| 7), Ok(7));
        assert_eq!(
            super::catch(|| -> () { panic!("boom") }),
            Err("boom".to_owned())
        );
        let n = 3;
        assert_eq!(
            super::catch(|| -> () { panic!("formatted {n}") }),
            Err("formatted 3".to_owned())
        );
    }

    /// The payload's own `Drop` panicking must not unwind past the guard.
    #[test]
    #[cfg_attr(miri, ignore = "leaks the second payload on purpose (see `dispose`)")]
    fn a_payload_that_panics_as_it_drops_does_not_escape() {
        struct Bomb;
        impl Drop for Bomb {
            fn drop(&mut self) {
                panic!("in the payload's drop");
            }
        }
        let caught = super::catch(|| -> () { std::panic::panic_any(Bomb) });
        assert_eq!(caught, Err("(a panic with no message)".to_owned()));
    }

    use super::*;

    /// Builds a params block the way the server does: [count, arg, arg, …].
    fn params(args: &[Cell]) -> Vec<Cell> {
        let mut v = Vec::with_capacity(args.len() + 1);
        v.push(args.len() as Cell);
        v.extend_from_slice(args);
        v
    }

    fn amx() -> Amx {
        unsafe { Amx::from_raw(core::ptr::null_mut()) }
    }

    #[test]
    fn arguments_are_counted_from_the_first_cell() {
        let amx = amx();
        let p = params(&[10, 20, 30]);
        let args = unsafe { Args::new(&amx, p.as_ptr()) };
        assert_eq!(args.len(), 3);
        assert_eq!(args.cell(0), Some(10));
        assert_eq!(args.cell(2), Some(30));
        // Reading past the end yields None rather than whatever follows in memory.
        assert_eq!(args.cell(3), None);
    }

    #[test]
    fn arguments_are_read_in_order() {
        let amx = amx();
        let p = params(&[7, Cell::from(1.5f32.to_bits() as i32), 0, -3]);
        let mut args = unsafe { Args::new(&amx, p.as_ptr()) };
        assert_eq!(args.next_int(), Some(7));
        // Without a host the width defaults to 32, where a float is an f32's bits. A cast
        // here would turn 1.5 into 1069547520 and the bug would look like gameplay.
        assert_eq!(args.next_float(), Some(1.5));
        assert_eq!(args.next_bool(), Some(false));
        assert_eq!(args.next_i32(), Some(-3));
        assert_eq!(args.next_int(), None, "past the end");
    }

    #[test]
    fn floats_follow_the_width_of_the_script() {
        for value in [1.5, -0.25, 1234.5] {
            assert_eq!(cell_to_float(float_to_cell(value, 32), 32), value);
            assert_eq!(cell_to_float(float_to_cell(value, 64), 64), value);
        }
        // A 32-bit script keeps a negative float's bits as a negative cell, sign-extended
        // when widened — and reads back the same.
        let cell = float_to_cell(-2.0, 32);
        assert!(cell < 0);
        assert_eq!(cell_to_float(cell, 32), -2.0);
        // A 64-bit script holds full double precision.
        let precise = 0.1f64 + 0.2;
        assert_eq!(cell_to_float(float_to_cell(precise, 64), 64), precise);
    }

    #[test]
    fn a_null_or_negative_params_block_yields_no_arguments() {
        let amx = amx();
        let none = unsafe { Args::new(&amx, core::ptr::null()) };
        assert_eq!(none.len(), 0);

        let bad = [-2 as Cell, 1, 2];
        let args = unsafe { Args::new(&amx, bad.as_ptr()) };
        assert_eq!(args.len(), 0);
        assert_eq!(args.cell(0), None);
    }

    #[test]
    fn a_buffer_and_an_array_take_their_size_from_the_script() {
        let amx = amx();
        let p = params(&[0x100, 64, 0x200, 3]);
        let mut args = unsafe { Args::new(&amx, p.as_ptr()) };
        assert_eq!(args.next_buffer().expect("a buffer").capacity(), 64);
        assert_eq!(args.next_array().expect("an array").len(), 3);
        assert_eq!(args.next_int(), None);
    }

    #[test]
    fn a_buffer_with_a_missing_size_holds_nothing_rather_than_anything() {
        let amx = amx();
        let p = params(&[0x100]);
        let mut args = unsafe { Args::new(&amx, p.as_ptr()) };
        assert_eq!(args.next_buffer().unwrap().capacity(), 0);
        let p = params(&[0x100, -5]);
        let mut args = unsafe { Args::new(&amx, p.as_ptr()) };
        assert!(args.next_array().unwrap().is_empty());
    }

    #[test]
    fn the_plugin_lock_skips_a_re_entry_and_survives_a_panic() {
        let mutex = std::sync::Mutex::new(1);
        {
            let first = lock_plugin(&mutex).expect("free");
            assert_eq!(*first, 1);
            // The same thread coming back while still inside would wait on itself forever.
            assert!(lock_plugin(&mutex).is_none(), "a re-entry is skipped");
        }
        assert!(
            lock_plugin(&mutex).is_some(),
            "and once out, it is free again"
        );

        // A panic while holding it poisons the mutex; the next entry takes it back.
        let _ = std::panic::catch_unwind(|| {
            let _held = lock_plugin(&mutex).unwrap();
            panic!("inside the plugin");
        });
        assert!(mutex.is_poisoned());
        let mut again = lock_plugin(&mutex).expect("recovered");
        *again += 1;
        drop(again);
        assert!(!mutex.is_poisoned());
        assert_eq!(*mutex.lock().unwrap(), 2);
    }

    #[test]
    fn event_arguments_are_read_as_the_host_passed_them() {
        let text = "olá";
        let raw = [
            crate::Value {
                kind: value_kind::CELL,
                len: 0,
                cell: 7,
                real: 0.0,
                data: core::ptr::null_mut(),
            },
            crate::Value {
                kind: value_kind::STRING,
                len: text.len() as u32,
                cell: 0,
                real: 0.0,
                data: text.as_ptr().cast_mut().cast(),
            },
            crate::Value {
                kind: 99,
                len: 0,
                cell: 0,
                real: 0.0,
                data: core::ptr::null_mut(),
            },
        ];
        let args = unsafe { event_args(raw.as_ptr(), 3) };
        assert_eq!(
            args,
            vec![EventArg::Int(7), EventArg::Text("olá"), EventArg::Text("")]
        );
        assert_eq!(args[0].int(), Some(7));
        assert_eq!(args[1].text(), Some("olá"));
        assert!(unsafe { event_args(core::ptr::null(), 4) }.is_empty());
    }

    #[test]
    fn leave_reasons_read_from_their_codes() {
        assert_eq!(LeaveReason::from_code(1), LeaveReason::Quit);
        assert_eq!(LeaveReason::from_code(2), LeaveReason::Kicked);
        assert_eq!(LeaveReason::from_code(0), LeaveReason::Timeout);
        assert_eq!(LeaveReason::from_code(99), LeaveReason::Timeout);
    }

    fn table(size: usize) -> HostApi {
        extern "C" fn reg(_: *mut crate::Amx, _: *const c_char, _: crate::NativeFn) -> bool {
            false
        }
        extern "C" fn call(
            _: *mut crate::Amx,
            _: *const c_char,
            _: *mut crate::Value,
            _: u32,
            _: *mut Cell,
        ) -> i32 {
            call_status::MISSING
        }
        extern "C" fn get_cell(_: *mut crate::Amx, _: Cell, _: *mut Cell) -> bool {
            false
        }
        extern "C" fn set_cell(_: *mut crate::Amx, _: Cell, _: Cell) -> bool {
            false
        }
        extern "C" fn get_string(_: *mut crate::Amx, _: Cell, _: *mut c_char, _: u32) -> i64 {
            -1
        }
        extern "C" fn set_string(_: *mut crate::Amx, _: Cell, _: *const c_char, _: u32) -> bool {
            false
        }
        extern "C" fn get_array(_: *mut crate::Amx, _: Cell, _: *mut Cell, _: u32) -> bool {
            false
        }
        extern "C" fn set_array(_: *mut crate::Amx, _: Cell, _: *const Cell, _: u32) -> bool {
            false
        }
        extern "C" fn bits(_: *mut crate::Amx) -> u32 {
            32
        }
        extern "C" fn id(_: *mut crate::Amx) -> i32 {
            -1
        }
        extern "C" fn script(_: i32) -> *mut crate::Amx {
            core::ptr::null_mut()
        }
        extern "C" fn count() -> u32 {
            0
        }
        extern "C" fn post(_: crate::PostFn, _: *mut c_void) -> bool {
            false
        }
        extern "C" fn log(_: u32, _: u32, _: *const c_char) {}
        extern "C" fn post_after(_: u32, _: crate::PostFn, _: *mut c_void) -> bool {
            false
        }
        extern "C" fn caller(_: *mut crate::Amx, _: *mut c_char, _: u32) -> i64 {
            0
        }
        extern "C" fn hook_set(_: *mut crate::Amx, _: crate::DebugHookFn, _: *mut c_void) -> bool {
            false
        }
        extern "C" fn locate(_: *mut crate::Amx, _: Cell, _: *mut c_char, _: u32) -> i64 {
            0
        }
        HostApi {
            abi_version: crate::ABI_VERSION,
            size: size as u32,
            register_native: reg,
            call_public: call,
            call_native: call,
            get_cell,
            set_cell,
            get_string,
            set_string,
            get_array,
            set_array,
            cell_bits: bits,
            script_id: id,
            script,
            script_count: count,
            post,
            log,
            post_after,
            plugin: 0,
            caller,
            add_debug_hook: hook_set,
            remove_debug_hook: hook_set,
            locate,
        }
    }

    /// A line reaches the host's `log` at its level, under the plugin's number, unless the
    /// plugin's level is below it; with the `log` feature, the `log` crate's lines too.
    #[test]
    fn lines_reach_the_host_as_the_level_allows() {
        static SEEN: std::sync::Mutex<Vec<(u32, u32, String)>> = std::sync::Mutex::new(Vec::new());
        extern "C" fn capture(plugin: u32, level: u32, text: *const c_char) {
            let text = unsafe { CStr::from_ptr(text) }
                .to_string_lossy()
                .into_owned();
            SEEN.lock().unwrap().push((plugin, level, text));
        }
        let mut host = table(core::mem::size_of::<HostApi>());
        host.log = capture;
        host.plugin = 7;
        let host: &'static HostApi = Box::leak(Box::new(host));
        assert!(unsafe { set_host(host) });
        let seen = || SEEN.lock().unwrap().clone();

        super::log::info("plain");
        assert!(seen().contains(&(7, 2, "plain".to_owned())));
        super::log::set_level(super::log::Level::Warn);
        super::log::info("held back");
        super::log::warn("let through");
        super::log::set_level(super::log::Level::Debug);
        assert!(
            !seen().iter().any(|(_, _, t)| t == "held back"),
            "{:?}",
            seen()
        );
        assert!(seen().contains(&(7, 1, "let through".to_owned())));

        #[cfg(feature = "log")]
        {
            super::log::install_bridge();
            ::log::warn!(target: "driver", "pool exhausted");
            ::log::trace!(target: "driver", "fine detail");
            assert!(
                seen().contains(&(7, 1, "driver: pool exhausted".to_owned())),
                "{:?}",
                seen()
            );
            assert!(
                !seen().iter().any(|(_, _, t)| t.contains("fine detail")),
                "trace stays below the bridge's Debug ceiling: {:?}",
                seen()
            );
        }
    }

    #[test]
    fn a_host_smaller_than_the_base_table_is_refused() {
        let small = table(HOST_API_BASE_SIZE - 1);
        assert!(!unsafe { set_host(&small) });
    }

    #[test]
    fn a_field_past_the_hosts_table_is_absent_rather_than_read() {
        // What a plugin built against a newer SDK sees on an older server.
        let t = table(HOST_API_BASE_SIZE);
        let before_log = Host {
            table: &t,
            size: offset_of!(HostApi, log),
        };
        assert!(before_log.post().is_some());
        assert!(before_log.log().is_none());
        assert!(before_log.plugin().is_none());
        let whole = Host {
            table: &t,
            size: HOST_API_BASE_SIZE,
        };
        assert!(whole.log().is_some());
    }
}

#[cfg(all(test, feature = "testing"))]
mod debug_hook_tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn a_debug_hook_sees_lines_can_stop_and_is_freed_when_removed() {
        let server = crate::testing::Server::start();
        unsafe { set_host(server.table()) };
        let script = server.script(32);
        script.set_line(16, "run (mode.pwn:12)");
        let amx = unsafe { Amx::from_raw(script.amx()) };
        let seen = Rc::new(RefCell::new(Vec::new()));
        let log = Rc::clone(&seen);
        let hook = amx
            .add_debug_hook(move |amx, at| {
                log.borrow_mut().push(amx.locate(at.cip));
                at.pri != 99
            })
            .expect("added");
        let at = |pri| crate::Registers {
            cip: 16,
            pri,
            ..Default::default()
        };
        assert!(script.step(at(1)));
        assert!(!script.step(at(99)), "false stops the script");
        assert_eq!(
            *seen.borrow(),
            vec![Some("run (mode.pwn:12)".to_owned()); 2]
        );
        assert_eq!(Rc::strong_count(&seen), 2, "the hook holds its closure");
        assert!(amx.remove_debug_hook(hook));
        assert_eq!(Rc::strong_count(&seen), 1, "removed, the closure is freed");
        assert!(script.step(at(99)), "no hook, nothing stops it");
    }

    #[test]
    fn a_hook_that_panics_lets_the_script_go_on() {
        let server = crate::testing::Server::start();
        unsafe { set_host(server.table()) };
        let script = server.script(32);
        let amx = unsafe { Amx::from_raw(script.amx()) };
        let hook = amx
            .add_debug_hook(|_, _| panic!("a hook that goes wrong"))
            .unwrap();
        assert!(script.step(crate::Registers::default()));
        assert!(server.logged("a debug hook panicked"));
        assert!(amx.remove_debug_hook(hook));
    }
}

#[cfg(all(test, feature = "testing"))]
mod later_tests {
    use super::*;
    use crate::testing::Received;
    use core::time::Duration;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn a_reply_calls_its_public_at_the_next_tick_from_another_thread() {
        let server = crate::testing::Server::start();
        unsafe { set_host(server.table()) };
        let script = server.script(32);
        script.answer("OnDone", |_| 1);
        let reply = unsafe { Amx::from_raw(script.amx()) }
            .reply("OnDone")
            .unwrap();
        std::thread::spawn(move || {
            assert!(reply.send(vec![7.into(), "rows".into(), vec![1, 2].into()]));
        })
        .join()
        .unwrap();
        assert!(script.calls("OnDone").is_empty(), "not before the tick");
        assert_eq!(server.tick(), 1);
        assert_eq!(
            script.calls("OnDone"),
            vec![vec![
                Received::Int(7),
                Received::Text("rows".into()),
                Received::Array(vec![1, 2])
            ]]
        );
    }

    #[test]
    fn a_timer_repeats_until_cancelled_and_after_runs_once() {
        let server = crate::testing::Server::start();
        unsafe { set_host(server.table()) };
        let count = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&count);
        let timer = crate::timer::every(Duration::ZERO, move || {
            c.fetch_add(1, Ordering::Relaxed);
        })
        .unwrap();
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(2));
            server.tick();
        }
        assert_eq!(count.load(Ordering::Relaxed), 3);
        timer.cancel();
        std::thread::sleep(Duration::from_millis(2));
        server.tick();
        assert_eq!(count.load(Ordering::Relaxed), 3, "cancelled, it stops");
        assert_eq!(server.queued(), 0, "and leaves nothing queued");

        let once = Arc::new(AtomicUsize::new(0));
        let o = Arc::clone(&once);
        let cancelled = crate::timer::after(Duration::ZERO, || panic!("never runs")).unwrap();
        cancelled.cancel();
        crate::timer::after(Duration::ZERO, move || {
            o.fetch_add(1, Ordering::Relaxed);
        })
        .unwrap();
        server.run_all();
        assert_eq!(once.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_throttled_line_is_written_once_and_counts_what_it_held_back() {
        let server = crate::testing::Server::start();
        unsafe { set_host(server.table()) };
        let every = Duration::from_millis(40);
        for _ in 0..5 {
            log::throttled(log::Level::Warn, "test-db", every, "db unreachable");
        }
        assert_eq!(
            server
                .logs()
                .iter()
                .filter(|(_, l)| l.contains("db unreachable"))
                .count(),
            1
        );
        std::thread::sleep(every);
        log::throttled(log::Level::Warn, "test-db", every, "db unreachable");
        assert!(server.logged("db unreachable (4 more like it held back)"));
    }

    #[test]
    fn a_slow_native_is_reported() {
        let server = crate::testing::Server::start();
        unsafe { set_host(server.table()) };
        set_slow_native(Some(Duration::from_millis(5)));
        drop(time_native("Fast_Native"));
        {
            let _timed = time_native("Slow_Native");
            std::thread::sleep(Duration::from_millis(10));
        }
        set_slow_native(Some(Duration::from_millis(50)));
        assert!(!server.logged("Fast_Native"));
        assert!(server.logged("native Slow_Native held the script thread for"));
    }
}
