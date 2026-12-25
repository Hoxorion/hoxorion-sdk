// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors

//! Floats cross into scripts of 32- and 64-bit cells: any value, any width, no panic, and
//! a value that fits comes back as itself.
#![no_main]

use hoxorion_sdk::safe::{cell_to_float, float_to_cell};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: (f64, i64, u8)| {
    let (value, cell, width) = input;
    let bits = if width % 2 == 0 { 32 } else { 64 };
    let _ = cell_to_float(cell, bits);
    let back = cell_to_float(float_to_cell(value, bits), bits);
    if bits == 64 {
        assert!(back.to_bits() == value.to_bits() || (back.is_nan() && value.is_nan()));
    } else if (value as f32) as f64 == value {
        assert!(back.to_bits() == value.to_bits() || (back.is_nan() && value.is_nan()));
    }
});
