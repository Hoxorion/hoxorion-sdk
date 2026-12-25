// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors
//
// Written from the plugin's natives.
#if defined _inc_hello
    #endinput
#endif
#define _inc_hello

/// Writes "Hello, <name>!" into `out`; returns the length of `name`.
native Hello_Greet(const name[], out[], out_size = sizeof(out));

/// Doubles `value` on a thread of its own, then calls `OnHelloDone` from the script thread.
native Hello_Slow(value);

/// How many greetings so far.
native Hello_Greeted();

// Called by the plugin on the scripts.

/// The slow work of `Hello_Slow` finished, with its result.
forward OnHelloDone(value);
