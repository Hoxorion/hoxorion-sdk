// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors

//! The part plugin authors actually write against.
//!
//! Everything in the crate root is the raw C-ABI contract, and it is there because Rust
//! has no stable ABI — not because anyone should type it. This module is the whole point:
//! a plugin author writes safe Rust with ordinary types, and the `unsafe` lives here, once.
//!
//! ```ignore
//! use hoxorion_sdk::prelude::*;
//!
//! #[native(name = "Hello_Greet")]
//! fn greet(amx: &Amx, name: AmxStr, out: AmxBuf) -> Cell {
//!     out.write(&format!("Hello, {}!", name.as_str()));
//!     name.as_str().len() as Cell
//! }
//! ```
//!
//! # Why arguments go through the host
//!
//! A plugin cannot reach into AMX memory itself: it does not share an address space model
//! with the server's VM, and letting it try is exactly how the C AMX ends up with plugins
//! reading past the end of a buffer. Every access here calls back into the server, which
//! bounds-checks it. That costs a function call and buys the guarantee that a plugin
//! cannot corrupt a script's memory.

use core::ffi::{c_char, CStr};

use core::mem::offset_of;
use core::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

use crate::{
    CallPublicFn, Cell, GetCellFn, GetStringFn, HostApi, LogFn, RegisterNativeFn, SetCellFn,
    SetStringFn, HOST_API_BASE_SIZE,
};

/// Longest string this SDK will read out of a script in one go.
///
/// A ceiling, not a guess: a script controls the length, so an unbounded read is a script
/// deciding how much the plugin allocates.
pub const MAX_STRING: usize = 64 * 1024;

/// The host table and how many bytes of it the host built, stored when the plugin loads.
///
/// A raw pointer and never a `&HostApi`: a plugin built against a newer SDK has a larger
/// `HostApi` than the server's table, and a reference promises all of it exists — making
/// one would be undefined behaviour before a single field is read. Atomics rather than a
/// `static mut`, so a native running on another thread can never race the store.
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
    (!table.is_null()).then(|| Host { table, size: HOST_SIZE.load(Ordering::Relaxed) })
}

/// The server's function table, read one field at a time.
///
/// Every accessor answers `None` for a field this server's table does not have, so a
/// plugin built against a newer SDK degrades on an older server instead of reading past
/// the end of its memory.
#[derive(Clone, Copy)]
pub struct Host {
    table: *const HostApi,
    size: usize,
}

impl Host {
    /// The field at `offset`, if the host's table reaches past it.
    ///
    /// # Safety
    /// `offset` must be a field of `HostApi` whose type is `T`. The accessors below pass
    /// `offset_of!` of the field whose type they return, and nothing else calls this.
    unsafe fn field<T: Copy>(&self, offset: usize) -> Option<T> {
        if offset + core::mem::size_of::<T>() > self.size {
            return None;
        }
        // SAFETY: `table` came from `set_host`, which the server gave a table that lives as
        // long as the plugin. The host says it built `size` bytes of it, and the field ends
        // inside them. The table is filled in before it is handed over and never written
        // again, and the caller guarantees the field is a `T`.
        Some(unsafe { self.table.cast::<u8>().add(offset).cast::<T>().read() })
    }

    pub fn register_native(&self) -> Option<RegisterNativeFn> {
        // SAFETY: the offset is that of `register_native`, a `RegisterNativeFn`.
        unsafe { self.field(offset_of!(HostApi, register_native)) }
    }

    pub fn call_public(&self) -> Option<CallPublicFn> {
        // SAFETY: the offset is that of `call_public`, a `CallPublicFn`.
        unsafe { self.field(offset_of!(HostApi, call_public)) }
    }

    pub fn get_cell(&self) -> Option<GetCellFn> {
        // SAFETY: the offset is that of `get_cell`, a `GetCellFn`.
        unsafe { self.field(offset_of!(HostApi, get_cell)) }
    }

    pub fn set_cell(&self) -> Option<SetCellFn> {
        // SAFETY: the offset is that of `set_cell`, a `SetCellFn`.
        unsafe { self.field(offset_of!(HostApi, set_cell)) }
    }

    pub fn get_string(&self) -> Option<GetStringFn> {
        // SAFETY: the offset is that of `get_string`, a `GetStringFn`.
        unsafe { self.field(offset_of!(HostApi, get_string)) }
    }

    pub fn set_string(&self) -> Option<SetStringFn> {
        // SAFETY: the offset is that of `set_string`, a `SetStringFn`.
        unsafe { self.field(offset_of!(HostApi, set_string)) }
    }

    pub fn log(&self) -> Option<LogFn> {
        // SAFETY: the offset is that of `log`, a `LogFn`.
        unsafe { self.field(offset_of!(HostApi, log)) }
    }
}

// The accessors above must return exactly each field's type; if a field's type changes
// and an accessor is not updated with it, this stops compiling.
const _: () = {
    let _: fn(&HostApi) -> RegisterNativeFn = |h| h.register_native;
    let _: fn(&HostApi) -> CallPublicFn = |h| h.call_public;
    let _: fn(&HostApi) -> GetCellFn = |h| h.get_cell;
    let _: fn(&HostApi) -> SetCellFn = |h| h.set_cell;
    let _: fn(&HostApi) -> GetStringFn = |h| h.get_string;
    let _: fn(&HostApi) -> SetStringFn = |h| h.set_string;
    let _: fn(&HostApi) -> LogFn = |h| h.log;
};

/// A loaded script, as a plugin sees it: an opaque handle plus the operations the host
/// offers on it.
///
/// Deliberately not `Clone` or `Send`. A handle is only valid for the call that produced
/// it — storing one and using it later would be a pointer to a script that may since have
/// unloaded, which is the plugin bug that is hardest to attribute afterwards.
pub struct Amx {
    raw: *mut crate::Amx,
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

    /// Reads one cell at an AMX address.
    pub fn get_cell(&self, addr: Cell) -> Option<Cell> {
        let get_cell = host()?.get_cell()?;
        let mut out = 0;
        get_cell(self.raw, addr, &mut out).then_some(out)
    }

    /// Writes one cell — how a native returns through a by-reference parameter.
    pub fn set_cell(&self, addr: Cell, value: Cell) -> bool {
        host().and_then(|h| h.set_cell()).is_some_and(|set_cell| set_cell(self.raw, addr, value))
    }

    /// Reads the Pawn string at `addr`.
    pub fn get_string(&self, addr: Cell) -> Option<String> {
        let get_string = host()?.get_string()?;
        let mut buf = vec![0u8; MAX_STRING];
        let written = get_string(self.raw, addr, buf.as_mut_ptr() as *mut c_char, buf.len() as u32);
        if written < 0 {
            return None;
        }
        buf.truncate(written as usize);
        String::from_utf8(buf).ok()
    }

    /// Writes `text` at `addr`, using at most `max` cells including the terminator.
    pub fn set_string(&self, addr: Cell, text: &str, max: usize) -> bool {
        let Some(set_string) = host().and_then(|h| h.set_string()) else { return false };
        // A NUL inside the text would truncate the Pawn string at a point the author did
        // not choose, so it is refused rather than silently cutting the message short.
        let Ok(c) = std::ffi::CString::new(text) else { return false };
        set_string(self.raw, addr, c.as_ptr(), max as u32)
    }

    /// Calls a public in this script.
    ///
    /// Returns `None` when the script does not define it — not an error: no script defines
    /// every callback a plugin might look for.
    pub fn call_public(&self, name: &str) -> Option<Cell> {
        let call_public = host()?.call_public()?;
        let c = std::ffi::CString::new(name).ok()?;
        let mut out = 0;
        call_public(self.raw, c.as_ptr(), &mut out).then_some(out)
    }
}

/// A string argument, already read out of the script.
///
/// Owned rather than borrowed: the bytes live in the SCRIPT's memory, and handing out a
/// borrow of them would be a reference into a machine the plugin does not control the
/// lifetime of.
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
/// the script actually allocated — the caller's `sizeof(buf)` is honoured rather than
/// trusted to the plugin author's memory.
pub struct AmxBuf {
    addr: Cell,
    raw: *mut crate::Amx,
    max: usize,
}

impl AmxBuf {
    /// Writes `text`, truncating to what the script's buffer can hold.
    pub fn write(&self, text: &str) -> bool {
        let amx = Amx { raw: self.raw };
        amx.set_string(self.addr, text, self.max)
    }

    /// How many cells the script said the buffer holds.
    pub fn capacity(&self) -> usize {
        self.max
    }
}

/// Reads a native's arguments in signature order.
///
/// The AMX convention is `params[0]` = argument size IN BYTES, then the arguments. That
/// indirection is real and this is where it stops: a plugin author sees typed values.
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
            // Bytes → cells. A malformed count yields zero arguments rather than a wild
            // read: the plugin then fails its own argument checks and returns, which is a
            // far better outcome than reading whatever follows in memory.
            let bytes = unsafe { *params };
            if bytes < 0 { 0 } else { bytes as usize / core::mem::size_of::<Cell>() }
        };
        Self { amx, params, count, next: 0 }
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
        // +1 because params[0] is the size, not an argument.
        Some(unsafe { *self.params.add(index + 1) })
    }

    /// The next argument as an integer.
    pub fn next_int(&mut self) -> Option<Cell> {
        let v = self.cell(self.next)?;
        self.next += 1;
        Some(v)
    }

    /// The next argument as a float.
    ///
    /// Pawn stores a float in a cell by REINTERPRETING its bits, not by converting, so
    /// this transmutes rather than casts. Casting would turn `1.5` into `1069547520`.
    pub fn next_float(&mut self) -> Option<f32> {
        Some(f32::from_bits(self.next_int()? as u32))
    }

    /// The next argument as a string, read out of the script.
    pub fn next_string(&mut self) -> Option<AmxStr> {
        let addr = self.cell(self.next)?;
        self.next += 1;
        self.amx.get_string(addr).map(AmxStr)
    }

    /// The next argument as an output buffer, sized by the argument AFTER it.
    ///
    /// Pawn's own convention: `native F(out[], size = sizeof(out))`. Taking the size from
    /// the script rather than guessing is what makes writing back safe.
    pub fn next_buffer(&mut self) -> Option<AmxBuf> {
        let addr = self.cell(self.next)?;
        let max = self.cell(self.next + 1).unwrap_or(0).max(0) as usize;
        self.next += 2;
        Some(AmxBuf { addr, raw: self.amx.raw, max })
    }

    /// The next argument as an address to write a single cell back to.
    pub fn next_ref(&mut self) -> Option<Cell> {
        let v = self.cell(self.next)?;
        self.next += 1;
        Some(v)
    }
}

/// Log levels, matching the server's.
pub mod log {
    use super::{host, CStr};

    fn write(level: u32, text: &str) {
        let Some(log) = host().and_then(|h| h.log()) else { return };
        // A NUL in the middle would truncate the line; replaced rather than dropped, so a
        // log call never silently produces nothing.
        let cleaned = text.replace('\0', "?");
        let Ok(c) = std::ffi::CString::new(cleaned) else { return };
        log(level, c.as_ptr());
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

    /// Reads a C string the host handed back, for completeness.
    ///
    /// # Safety
    ///
    /// `s` is null or points to a NUL-terminated string that stays valid for the call.
    pub unsafe fn from_c(s: *const core::ffi::c_char) -> Option<String> {
        if s.is_null() {
            return None;
        }
        // SAFETY: not null, and the caller guarantees the rest.
        unsafe { CStr::from_ptr(s) }.to_str().ok().map(str::to_owned)
    }
}

/// What a plugin implements.
///
/// Every method has a default, so the smallest useful plugin is a struct and one native.
/// That is deliberate: lifecycle boilerplate is a tax plugins should not pay for existing,
/// and nobody should write `AmxLoad`/`AmxUnload`/`Supports` to add one function.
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
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a params block the way the AMX does: [size_in_bytes, arg, arg, …].
    fn params(args: &[Cell]) -> Vec<Cell> {
        let mut v = Vec::with_capacity(args.len() + 1);
        v.push(std::mem::size_of_val(args) as Cell);
        v.extend_from_slice(args);
        v
    }

    fn amx() -> Amx {
        unsafe { Amx::from_raw(core::ptr::null_mut()) }
    }

    #[test]
    fn arguments_are_counted_from_the_byte_size_the_amx_passes() {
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
        let p = params(&[7, 1.5f32.to_bits() as Cell]);
        let mut args = unsafe { Args::new(&amx, p.as_ptr()) };
        assert_eq!(args.next_int(), Some(7));
        // Pawn stores a float by REINTERPRETING the bits. A cast here would turn 1.5 into
        // 1069547520 and the bug would look like a gameplay problem, not a type problem.
        assert_eq!(args.next_float(), Some(1.5));
        assert_eq!(args.next_int(), None, "past the end");
    }

    #[test]
    fn a_null_or_nonsense_params_block_yields_no_arguments() {
        // A script controls this. Reading a negative or absurd size as a count would be a
        // script deciding how far the plugin reads.
        let amx = amx();
        let none = unsafe { Args::new(&amx, core::ptr::null()) };
        assert_eq!(none.len(), 0);

        let bad = [-8 as Cell, 1, 2];
        let args = unsafe { Args::new(&amx, bad.as_ptr()) };
        assert_eq!(args.len(), 0);
        assert_eq!(args.cell(0), None);
    }

    #[test]
    fn a_buffer_takes_its_size_from_the_script() {
        // Pawn's own convention is `native F(out[], size = sizeof(out))`. Honouring the
        // declared size is what stops a native writing past what the script allocated.
        let amx = amx();
        let p = params(&[0x100, 64]);
        let mut args = unsafe { Args::new(&amx, p.as_ptr()) };
        let buf = args.next_buffer().expect("a buffer and its size");
        assert_eq!(buf.capacity(), 64);
        // Both cells were consumed, so the next read is past the end.
        assert_eq!(args.next_int(), None);
    }

    #[test]
    fn a_buffer_with_a_missing_size_holds_nothing_rather_than_anything() {
        // A script that passed the address but not the size must not be written into on a
        // guess.
        let amx = amx();
        let p = params(&[0x100]);
        let mut args = unsafe { Args::new(&amx, p.as_ptr()) };
        assert_eq!(args.next_buffer().unwrap().capacity(), 0);
    }

    #[test]
    fn nothing_works_before_the_host_is_set_but_nothing_crashes_either() {
        // A native cannot run before load, but a plugin that gets this wrong should get
        // `None`, not a jump through a null pointer.
        assert!(host().is_none() || host().is_some()); // whichever this test run saw
        let amx = amx();
        if host().is_none() {
            assert_eq!(amx.get_cell(0), None);
            assert!(!amx.set_cell(0, 1));
            assert_eq!(amx.get_string(0), None);
        }
    }

    extern "C" fn no_register(_: *mut crate::Amx, _: *const c_char, _: crate::NativeFn) -> bool { false }
    extern "C" fn no_call(_: *mut crate::Amx, _: *const c_char, _: *mut Cell) -> bool { false }
    extern "C" fn no_get_cell(_: *mut crate::Amx, _: Cell, _: *mut Cell) -> bool { false }
    extern "C" fn no_set_cell(_: *mut crate::Amx, _: Cell, _: Cell) -> bool { false }
    extern "C" fn no_get_string(_: *mut crate::Amx, _: Cell, _: *mut c_char, _: u32) -> i32 { -1 }
    extern "C" fn no_set_string(_: *mut crate::Amx, _: Cell, _: *const c_char, _: u32) -> bool { false }
    extern "C" fn no_log(_: u32, _: *const c_char) {}

    fn table(size: usize) -> HostApi {
        HostApi {
            abi_version: crate::ABI_VERSION,
            size: size as u32,
            register_native: no_register,
            call_public: no_call,
            get_cell: no_get_cell,
            set_cell: no_set_cell,
            get_string: no_get_string,
            set_string: no_set_string,
            log: no_log,
        }
    }

    #[test]
    fn a_host_smaller_than_the_base_table_is_refused() {
        // No honest host sends less than the base; one that does is not a host to trust with
        // calls, so the plugin refuses to load instead of guessing which fields are real.
        let small = table(HOST_API_BASE_SIZE - 1);
        assert!(!unsafe { set_host(&small) });
    }

    #[test]
    fn a_field_past_the_hosts_table_is_absent_rather_than_read() {
        // What a plugin built against a newer SDK sees on an older server: the table ends
        // before the field, so the field is None — never a read past the end.
        let t = table(HOST_API_BASE_SIZE);
        let before_log = Host { table: &t, size: offset_of!(HostApi, log) };
        assert!(before_log.set_string().is_some());
        assert!(before_log.log().is_none());
        let whole = Host { table: &t, size: HOST_API_BASE_SIZE };
        assert!(whole.log().is_some());
    }
}
