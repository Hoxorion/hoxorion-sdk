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
    CallFn, Cell, CellBitsFn, GetArrayFn, GetCellFn, GetStringFn, HOST_API_BASE_SIZE, HostApi,
    LogFn, PostAfterFn, PostTaskFn, RegisterNativeFn, ScriptCountFn, ScriptFn, ScriptIdFn,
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
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(task)).is_err() {
            super::log::error("a posted task panicked");
        }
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

/// Log lines through the server's logger. Callable from any thread.
pub mod log {
    use super::{CStr, host};

    fn write(level: u32, text: &str) {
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
