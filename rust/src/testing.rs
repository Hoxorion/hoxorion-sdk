// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors

//! A server in miniature, for a plugin's own `cargo test`: natives called, strings and
//! arrays read and written, publics answered, tasks run and log lines kept — no server, no
//! script compiled. Behind the `testing` feature, meant for `[dev-dependencies]`:
//!
//! ```toml
//! [dev-dependencies]
//! hoxorion-sdk = { path = "…", features = ["testing"] }
//! ```
//!
//! ```ignore
//! #[test]
//! fn greets() {
//!     let server = hoxorion_sdk::testing::Server::start();
//!     assert!(server.load(hoxorion_plugin_load));
//!     let script = server.script(32);
//!     script.load(hoxorion_plugin_amx_load);
//!     let name = script.string("World");
//!     let out = script.buffer(32);
//!     assert_eq!(script.call("Hello_Greet", &[name, out, 32]), Some(5));
//!     assert_eq!(script.read_string(out), "Hello, World!");
//! }
//! ```
//!
//! The plugin lives in a `static`, one per process, and a test binary runs its tests on
//! several threads: [`Server::start`] takes a lock the next test waits on, so one runs at a
//! time. Addresses are cell indexes into the script's memory, one character per cell.

use crate::{Amx, Cell, HostApi, NativeFn, PostFn, Value, call_status, value_kind};
use core::cell::RefCell;
use core::ffi::{c_char, c_void};
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// What a public or a native the test answers was given, read from the plugin's call.
#[derive(Debug, Clone, PartialEq)]
pub enum Received {
    Int(Cell),
    Float(f64),
    Text(String),
    Array(Vec<Cell>),
    /// One of the `Out` kinds: a place for the callee to write.
    Out,
}

impl Received {
    /// The integer, if this is one.
    pub fn int(&self) -> Option<Cell> {
        match self {
            Received::Int(v) => Some(*v),
            _ => None,
        }
    }

    /// The text, if this is one.
    pub fn text(&self) -> Option<&str> {
        match self {
            Received::Text(t) => Some(t),
            _ => None,
        }
    }
}

type Handler = Box<dyn FnMut(&[Received]) -> Cell>;

struct State {
    bits: u32,
    memory: Vec<Cell>,
    heap: usize,
    natives: HashMap<String, NativeFn>,
    handlers: HashMap<String, Handler>,
    calls: Vec<(String, Vec<Received>)>,
    caller: String,
    hooks: Vec<(crate::DebugHookFn, *mut c_void)>,
    lines: HashMap<Cell, String>,
}

/// Tasks the plugin posted, from any thread: (due, task, user).
static TASKS: Mutex<Vec<(Instant, PostFn, usize)>> = Mutex::new(Vec::new());
/// Log lines, from any thread: (level, text).
static LOGS: Mutex<Vec<(u32, String)>> = Mutex::new(Vec::new());
/// The script `script(0)` answers for, while a [`Script`] lives.
static CURRENT: Mutex<usize> = Mutex::new(0);
/// One test at a time.
static TURN: Mutex<()> = Mutex::new(());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs `f` with the state behind `amx`, borrowed only for `f`.
fn with<R>(amx: *mut Amx, f: impl FnOnce(&mut State) -> R) -> Option<R> {
    if amx.is_null() {
        return None;
    }
    // SAFETY: every handle this host gives out points at a `RefCell<State>` that a live
    // `Script` owns; plugins only hold one during the call it was handed in.
    let cell = unsafe { &*amx.cast::<RefCell<State>>() };
    let mut state = cell.try_borrow_mut().ok()?;
    Some(f(&mut state))
}

fn slot(state: &State, addr: Cell) -> Option<usize> {
    usize::try_from(addr)
        .ok()
        .filter(|a| *a < state.memory.len())
}

extern "C" fn register_native(amx: *mut Amx, name: *const c_char, func: NativeFn) -> bool {
    if name.is_null() {
        return false;
    }
    // SAFETY: the plugin passes a NUL-terminated name.
    let name = unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned();
    with(amx, |s| s.natives.insert(name, func)).is_some()
}

fn received(state: &State, v: &Value) -> Received {
    // SAFETY (each arm): the plugin lays out `data` with `len` items of the kind it says.
    match v.kind {
        value_kind::CELL => Received::Int(v.cell),
        value_kind::FLOAT => Received::Float(v.real),
        value_kind::STRING if !v.data.is_null() => {
            let bytes = unsafe { core::slice::from_raw_parts(v.data.cast::<u8>(), v.len as usize) };
            Received::Text(String::from_utf8_lossy(bytes).into_owned())
        }
        value_kind::ARRAY if !v.data.is_null() => Received::Array(
            unsafe { core::slice::from_raw_parts(v.data.cast::<Cell>(), v.len as usize) }.to_vec(),
        ),
        _ => {
            let _ = state;
            Received::Out
        }
    }
}

extern "C" fn call(
    amx: *mut Amx,
    name: *const c_char,
    args: *mut Value,
    count: u32,
    result: *mut Cell,
) -> i32 {
    if name.is_null() || (args.is_null() && count > 0) {
        return call_status::FAILED;
    }
    // SAFETY: as the host API promises the plugin, the other way round.
    let name = unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned();
    let args: &[Value] = if count == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(args, count as usize) }
    };
    let Some((handler, got)) = with(amx, |s| {
        let got: Vec<Received> = args.iter().map(|a| received(s, a)).collect();
        s.calls.push((name.clone(), got.clone()));
        (s.handlers.remove(&name), got)
    }) else {
        return call_status::FAILED;
    };
    let Some(mut handler) = handler else {
        return call_status::MISSING;
    };
    let value = handler(&got);
    with(amx, |s| {
        s.handlers.entry(name).or_insert(handler);
    });
    if !result.is_null() {
        // SAFETY: a non-null `result` is the caller's cell.
        unsafe { *result = value };
    }
    call_status::DONE
}

extern "C" fn get_cell(amx: *mut Amx, addr: Cell, out: *mut Cell) -> bool {
    let Some(v) = with(amx, |s| slot(s, addr).map(|a| s.memory[a])).flatten() else {
        return false;
    };
    // SAFETY: the plugin's own cell.
    unsafe { *out = v };
    true
}

extern "C" fn set_cell(amx: *mut Amx, addr: Cell, value: Cell) -> bool {
    with(amx, |s| {
        slot(s, addr).map(|a| s.memory[a] = value).is_some()
    })
    .unwrap_or(false)
}

extern "C" fn get_string(amx: *mut Amx, addr: Cell, buf: *mut c_char, cap: u32) -> i64 {
    let Some(text) = with(amx, |s| read_string(s, addr)).flatten() else {
        return -1;
    };
    if !buf.is_null() && cap > 0 {
        let mut end = text.len().min(cap as usize - 1);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        // SAFETY: `buf` holds `cap` bytes; `end + 1 <= cap`.
        unsafe {
            core::ptr::copy_nonoverlapping(text.as_ptr(), buf.cast::<u8>(), end);
            *buf.add(end) = 0;
        }
    }
    text.len() as i64
}

fn read_string(s: &State, addr: Cell) -> Option<String> {
    let start = slot(s, addr)?;
    let bytes: Vec<u8> = s.memory[start..]
        .iter()
        .take_while(|c| **c != 0)
        .map(|c| *c as u8)
        .collect();
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn write_string(s: &mut State, addr: Cell, text: &str, max: usize) -> bool {
    let Some(start) = slot(s, addr) else {
        return false;
    };
    if max == 0 || start + max > s.memory.len() {
        return false;
    }
    let mut end = text.len().min(max - 1);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    for (i, b) in text.as_bytes()[..end].iter().enumerate() {
        s.memory[start + i] = Cell::from(*b);
    }
    s.memory[start + end] = 0;
    true
}

extern "C" fn set_string(amx: *mut Amx, addr: Cell, text: *const c_char, max: u32) -> bool {
    if text.is_null() {
        return false;
    }
    // SAFETY: a NUL-terminated string from the plugin.
    let text = unsafe { CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned();
    with(amx, |s| write_string(s, addr, &text, max as usize)).unwrap_or(false)
}

extern "C" fn get_array(amx: *mut Amx, addr: Cell, out: *mut Cell, count: u32) -> bool {
    with(amx, |s| {
        let Some(start) = slot(s, addr).filter(|a| a + count as usize <= s.memory.len()) else {
            return false;
        };
        // SAFETY: `out` holds `count` cells.
        unsafe { core::ptr::copy_nonoverlapping(s.memory[start..].as_ptr(), out, count as usize) };
        true
    })
    .unwrap_or(false)
}

extern "C" fn set_array(amx: *mut Amx, addr: Cell, values: *const Cell, count: u32) -> bool {
    with(amx, |s| {
        let Some(start) = slot(s, addr).filter(|a| a + count as usize <= s.memory.len()) else {
            return false;
        };
        // SAFETY: `values` holds `count` cells.
        let values = unsafe { core::slice::from_raw_parts(values, count as usize) };
        s.memory[start..start + values.len()].copy_from_slice(values);
        true
    })
    .unwrap_or(false)
}

extern "C" fn cell_bits(amx: *mut Amx) -> u32 {
    with(amx, |s| s.bits).unwrap_or(0)
}

extern "C" fn script_id(amx: *mut Amx) -> i32 {
    if amx.is_null() { -1 } else { 0 }
}

extern "C" fn script(id: i32) -> *mut Amx {
    let current = *lock(&CURRENT);
    if id != 0 || current == 0 {
        return core::ptr::null_mut();
    }
    let amx = current as *mut Amx;
    // Not reachable while it is running, as on the server.
    // SAFETY: CURRENT holds the address of a live `RefCell<State>`.
    if unsafe { &*amx.cast::<RefCell<State>>() }
        .try_borrow_mut()
        .is_err()
    {
        return core::ptr::null_mut();
    }
    amx
}

extern "C" fn script_count() -> u32 {
    1
}

extern "C" fn post(run: PostFn, user: *mut c_void) -> bool {
    post_after(0, run, user)
}

extern "C" fn post_after(delay_ms: u32, run: PostFn, user: *mut c_void) -> bool {
    lock(&TASKS).push((
        Instant::now() + Duration::from_millis(u64::from(delay_ms)),
        run,
        user as usize,
    ));
    true
}

extern "C" fn log(_plugin: u32, level: u32, text: *const c_char) {
    if text.is_null() {
        return;
    }
    // SAFETY: a NUL-terminated line from the plugin.
    let text = unsafe { CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned();
    lock(&LOGS).push((level, text));
}

extern "C" fn caller(amx: *mut Amx, buf: *mut c_char, cap: u32) -> i64 {
    let Some(text) = with(amx, |s| s.caller.clone()) else {
        return -1;
    };
    if !buf.is_null() && cap > 0 {
        let c = CString::new(text.replace('\0', "")).unwrap_or_default();
        let bytes = c.as_bytes_with_nul();
        let n = bytes.len().min(cap as usize);
        // SAFETY: `buf` holds `cap` bytes.
        unsafe {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), buf.cast::<u8>(), n);
            *buf.add(n - 1) = 0;
        }
    }
    text.len() as i64
}

extern "C" fn add_debug_hook(amx: *mut Amx, hook: crate::DebugHookFn, user: *mut c_void) -> bool {
    with(amx, |s| {
        if !s
            .hooks
            .iter()
            .any(|h| h.0 as usize == hook as usize && h.1 == user)
        {
            s.hooks.push((hook, user));
        }
    })
    .is_some()
}

extern "C" fn remove_debug_hook(
    amx: *mut Amx,
    hook: crate::DebugHookFn,
    user: *mut c_void,
) -> bool {
    with(amx, |s| {
        let before = s.hooks.len();
        s.hooks
            .retain(|h| !(h.0 as usize == hook as usize && h.1 == user));
        s.hooks.len() != before
    })
    .unwrap_or(false)
}

extern "C" fn locate(amx: *mut Amx, address: Cell, buf: *mut c_char, cap: u32) -> i64 {
    let Some(text) = with(amx, |s| s.lines.get(&address).cloned().unwrap_or_default()) else {
        return -1;
    };
    if !buf.is_null() && cap > 0 {
        let c = CString::new(text.replace('\0', "")).unwrap_or_default();
        let bytes = c.as_bytes_with_nul();
        let n = bytes.len().min(cap as usize);
        // SAFETY: `buf` holds `cap` bytes.
        unsafe {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), buf.cast::<u8>(), n);
            *buf.add(n - 1) = 0;
        }
    }
    text.len() as i64
}

static TABLE: HostApi = HostApi {
    abi_version: crate::ABI_VERSION,
    size: core::mem::size_of::<HostApi>() as u32,
    register_native,
    call_public: call,
    call_native: call,
    get_cell,
    set_cell,
    get_string,
    set_string,
    get_array,
    set_array,
    cell_bits,
    script_id,
    script,
    script_count,
    post,
    log,
    post_after,
    plugin: 1,
    caller,
    add_debug_hook,
    remove_debug_hook,
    locate,
};

/// The test's server. Holding it is holding the turn: other tests wait until it drops.
pub struct Server {
    _turn: MutexGuard<'static, ()>,
}

impl Server {
    /// Takes the turn, with no task queued and no line logged.
    pub fn start() -> Server {
        let turn = lock(&TURN);
        lock(&TASKS).clear();
        lock(&LOGS).clear();
        Server { _turn: turn }
    }

    /// The host table, for a plugin entry point that takes it.
    pub fn table(&self) -> *const HostApi {
        &TABLE
    }

    /// Loads the plugin through its generated `hoxorion_plugin_load`.
    pub fn load(&self, load: extern "C" fn(*const HostApi) -> bool) -> bool {
        load(&TABLE)
    }

    /// A script with cells of `bits` (32 or 64) and 64 K cells of memory.
    pub fn script(&self, bits: u32) -> Script {
        let state = Box::new(RefCell::new(State {
            bits,
            memory: vec![0; 1 << 16],
            heap: 16,
            natives: HashMap::new(),
            handlers: HashMap::new(),
            calls: Vec::new(),
            caller: String::new(),
            hooks: Vec::new(),
            lines: HashMap::new(),
        }));
        *lock(&CURRENT) = &*state as *const RefCell<State> as usize;
        Script { state }
    }

    /// Every line logged so far, as (level, text): 0 error, 1 warn, 2 info, 3 debug.
    pub fn logs(&self) -> Vec<(u32, String)> {
        lock(&LOGS).clone()
    }

    /// Whether some logged line contains `text`.
    pub fn logged(&self, text: &str) -> bool {
        lock(&LOGS).iter().any(|(_, l)| l.contains(text))
    }

    /// Runs the tasks due now, as one tick would. Returns how many ran.
    pub fn tick(&self) -> usize {
        self.run(Instant::now())
    }

    /// Runs every task queued, due or not — what a server stopping does. Returns how many.
    pub fn run_all(&self) -> usize {
        self.run(Instant::now() + Duration::from_secs(u64::from(u32::MAX)))
    }

    fn run(&self, until: Instant) -> usize {
        let due: Vec<_> = {
            let mut tasks = lock(&TASKS);
            let (due, later): (Vec<_>, Vec<_>) = tasks.drain(..).partition(|t| t.0 <= until);
            *tasks = later;
            due
        };
        for (_, run, user) in &due {
            run(*user as *mut c_void);
        }
        due.len()
    }

    /// How many tasks wait.
    pub fn queued(&self) -> usize {
        lock(&TASKS).len()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // What is still queued holds memory only running it frees.
        self.run_all();
    }
}

/// One script, its memory and the natives plugins gave it.
pub struct Script {
    state: Box<RefCell<State>>,
}

impl Drop for Script {
    fn drop(&mut self) {
        let mut current = lock(&CURRENT);
        if *current == &*self.state as *const RefCell<State> as usize {
            *current = 0;
        }
    }
}

impl Script {
    /// The handle plugins get.
    pub fn amx(&self) -> *mut Amx {
        (&*self.state as *const RefCell<State>)
            .cast_mut()
            .cast::<Amx>()
    }

    /// Hands the script to the plugin's `hoxorion_plugin_amx_load`, which registers natives.
    pub fn load(&self, amx_load: extern "C" fn(*mut Amx)) {
        amx_load(self.amx());
    }

    /// Calls native `name`, as the script would; `None` when no plugin registered it.
    pub fn call(&self, name: &str, args: &[Cell]) -> Option<Cell> {
        let native = self.state.borrow().natives.get(name).copied()?;
        let mut params = Vec::with_capacity(args.len() + 1);
        params.push(args.len() as Cell);
        params.extend_from_slice(args);
        Some(native(self.amx(), params.as_ptr()))
    }

    /// The names of the natives registered.
    pub fn natives(&self) -> Vec<String> {
        let mut names: Vec<_> = self.state.borrow().natives.keys().cloned().collect();
        names.sort();
        names
    }

    fn alloc(&self, cells: usize) -> Cell {
        let mut s = self.state.borrow_mut();
        let at = s.heap;
        s.heap += cells;
        assert!(
            s.heap <= s.memory.len(),
            "the test script ran out of memory"
        );
        at as Cell
    }

    /// `text` placed in the script's memory; its address.
    pub fn string(&self, text: &str) -> Cell {
        let at = self.alloc(text.len() + 1);
        write_string(&mut self.state.borrow_mut(), at, text, text.len() + 1);
        at
    }

    /// `cells` zeroed cells, for a native to write into; their address.
    pub fn buffer(&self, cells: usize) -> Cell {
        self.alloc(cells.max(1))
    }

    /// `values` placed in the script's memory; their address.
    pub fn array(&self, values: &[Cell]) -> Cell {
        let at = self.alloc(values.len().max(1));
        let start = at as usize;
        self.state.borrow_mut().memory[start..start + values.len()].copy_from_slice(values);
        at
    }

    /// The cell at `addr`.
    pub fn cell(&self, addr: Cell) -> Cell {
        self.state.borrow().memory[addr as usize]
    }

    /// `value` as a `Float:` of this script's width.
    pub fn float(&self, value: f64) -> Cell {
        crate::safe::float_to_cell(value, self.state.borrow().bits)
    }

    /// A `Float:` cell of this script, decoded.
    pub fn read_float(&self, cell: Cell) -> f64 {
        crate::safe::cell_to_float(cell, self.state.borrow().bits)
    }

    /// The string at `addr`.
    pub fn read_string(&self, addr: Cell) -> String {
        read_string(&self.state.borrow(), addr).unwrap_or_default()
    }

    /// `count` cells starting at `addr`.
    pub fn read_array(&self, addr: Cell, count: usize) -> Vec<Cell> {
        let start = addr as usize;
        self.state.borrow().memory[start..start + count].to_vec()
    }

    /// Answers the public — or a server native the plugin calls — `name` with `f`. Without
    /// one the script "does not define" it.
    pub fn answer(&self, name: &str, f: impl FnMut(&[Received]) -> Cell + 'static) {
        self.state
            .borrow_mut()
            .handlers
            .insert(name.to_owned(), Box::new(f));
    }

    /// Each call the plugin made to the public or native `name`, with its arguments.
    pub fn calls(&self, name: &str) -> Vec<Vec<Received>> {
        self.state
            .borrow()
            .calls
            .iter()
            .filter(|(n, _)| n == name)
            .map(|(_, a)| a.clone())
            .collect()
    }

    /// What [`Amx::caller`](crate::safe::Amx::caller) answers inside a native, lines joined
    /// by `\n`.
    pub fn set_caller(&self, text: &str) {
        self.state.borrow_mut().caller = text.to_owned();
    }

    /// What `locate` answers for the code offset `cip`.
    pub fn set_line(&self, cip: Cell, text: &str) {
        self.state.borrow_mut().lines.insert(cip, text.to_owned());
    }

    /// Runs one line, as the server does at a break: every debug hook is called with
    /// `registers`. `false` when one stopped the script.
    pub fn step(&self, registers: crate::Registers) -> bool {
        let hooks = self.state.borrow().hooks.clone();
        let mut go_on = true;
        for (hook, user) in hooks {
            go_on &= hook(self.amx(), &registers, user);
        }
        go_on
    }
}
