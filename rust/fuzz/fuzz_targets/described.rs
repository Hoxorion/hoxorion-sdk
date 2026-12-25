// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors

//! A plugin's description (name, argument letters, names, doc) comes from another plugin
//! the server loaded: whatever it says, the include generated from it must be produced
//! without a panic, and read back by the comparer without a finding against itself.
#![no_main]

use hoxorion_sdk::include::{Described, compare_described, declarations_described};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|parts: (&str, Option<&str>, &str, &str)| {
    let (name, letters, params, doc) = parts;
    let Some(d) = Described::from_letters(name, letters) else {
        return;
    };
    let d = d.with_params(params).with_doc(doc);
    let natives = [d];
    let text = declarations_described("G", &natives, &[]);
    let findings = compare_described(&text, &natives, &[]);
    assert!(findings.is_empty(), "{findings:?} in\n{text}");
});
