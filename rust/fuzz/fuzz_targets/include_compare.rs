// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors

//! An include file is whatever is on the operator's disk: comparing any text with a
//! plugin's natives must answer, never panic or hang.
#![no_main]

use hoxorion_sdk::include::{Described, compare_described};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|text: &str| {
    let natives = [
        Described::from_letters("Mysql_Query", Some("isB"))
            .unwrap()
            .with_params("handle, query, out"),
        Described::from_letters("Mysql_Close", Some("i")).unwrap(),
        Described::from_letters("Untyped", None).unwrap(),
    ];
    let callbacks = [Described::from_letters("OnMysqlResult", Some("is")).unwrap()];
    let _ = compare_described(text, &natives, &callbacks);
    let _ = hoxorion_sdk::include::declarations_described("G", &natives, &callbacks);
});
