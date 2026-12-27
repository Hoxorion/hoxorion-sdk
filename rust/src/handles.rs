// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors

//! Handles for scripts: a number a script keeps for something the plugin holds.
//!
//! A script cannot hold a Rust value, only a cell. A [`HandleMap`] gives each value a
//! number, and finds the value again from the number the script hands back:
//!
//! ```ignore
//! static FILES: Mutex<HandleMap<File>> = Mutex::new(HandleMap::new());
//!
//! #[native("File_Open")]
//! fn open(path: AmxStr) -> Cell {
//!     match File::open(path.as_str()) {
//!         Ok(f) => FILES.lock().unwrap().insert(f),
//!         Err(_) => 0,
//!     }
//! }
//! ```
//!
//! Handles start at 1, so 0 is free to mean "none", and fit a 32-bit cell. A handle removed
//! is not given again until every other number has been, so a script holding one past
//! its time finds nothing rather than someone else's value.

use crate::Cell;
use std::collections::HashMap;

/// The largest handle: what a 32-bit script's cell holds.
const LAST: Cell = i32::MAX as Cell;

/// Values by handle. See the [module](self).
#[derive(Debug)]
pub struct HandleMap<T> {
    values: Option<HashMap<Cell, T>>,
    next: Cell,
}

impl<T> Default for HandleMap<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> HandleMap<T> {
    /// An empty map; `const`, so it can be a `static`.
    pub const fn new() -> Self {
        HandleMap {
            values: None,
            next: 1,
        }
    }

    /// Keeps `value`, and gives its handle. `0` only when all two billion handles are in
    /// use.
    pub fn insert(&mut self, value: T) -> Cell {
        let values = self.values.get_or_insert_with(HashMap::new);
        if values.len() >= LAST as usize {
            return 0;
        }
        while values.contains_key(&self.next) {
            self.next = if self.next >= LAST { 1 } else { self.next + 1 };
        }
        let handle = self.next;
        self.next = if handle >= LAST { 1 } else { handle + 1 };
        values.insert(handle, value);
        handle
    }

    /// The value behind `handle`.
    pub fn get(&self, handle: Cell) -> Option<&T> {
        self.values.as_ref()?.get(&handle)
    }

    /// The value behind `handle`, to change.
    pub fn get_mut(&mut self, handle: Cell) -> Option<&mut T> {
        self.values.as_mut()?.get_mut(&handle)
    }

    /// Takes the value behind `handle` out; the handle means nothing after.
    pub fn remove(&mut self, handle: Cell) -> Option<T> {
        self.values.as_mut()?.remove(&handle)
    }

    /// Whether `handle` has a value.
    pub fn contains(&self, handle: Cell) -> bool {
        self.get(handle).is_some()
    }

    /// How many values it holds.
    pub fn len(&self) -> usize {
        self.values.as_ref().map_or(0, HashMap::len)
    }

    /// Whether it holds none.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Every handle and its value, in no set order.
    pub fn iter(&self) -> impl Iterator<Item = (Cell, &T)> {
        self.values.iter().flatten().map(|(h, v)| (*h, v))
    }

    /// Drops every value. Handles keep counting from where they were.
    pub fn clear(&mut self) {
        if let Some(values) = self.values.as_mut() {
            values.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_start_at_one_and_are_not_given_again_at_once() {
        let mut map = HandleMap::new();
        let a = map.insert("a");
        let b = map.insert("b");
        assert_eq!((a, b), (1, 2));
        assert_eq!(map.remove(a), Some("a"));
        assert_eq!(map.get(a), None);
        assert_eq!(map.insert("c"), 3, "1 is not reused while others are free");
        assert_eq!(map.len(), 2);
        *map.get_mut(b).unwrap() = "B";
        assert_eq!(map.get(b), Some(&"B"));
    }

    #[test]
    fn past_the_last_handle_it_wraps_to_free_ones() {
        let mut map = HandleMap::new();
        map.next = LAST;
        assert_eq!(map.insert(1), LAST);
        assert_eq!(map.insert(2), 1);
        map.next = LAST;
        assert_eq!(map.insert(3), 2, "LAST and 1 are taken");
        assert!(map.iter().all(|(h, _)| h > 0 && h <= LAST));
    }
}
