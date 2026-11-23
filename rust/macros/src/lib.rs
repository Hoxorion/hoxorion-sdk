// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors

//! The macro that turns a plugin into a loadable library.
//!
//! # Why this is its own crate
//!
//! It is not a separate thing to learn or to depend on — it is part of `hoxorion-sdk`,
//! which re-exports it through its prelude. The split exists because Rust demands it: a
//! `proc-macro = true` crate may export proc macros and nothing else, so these cannot sit
//! in the same package as the types they generate code against. A plugin author writes
//! `hoxorion-sdk` in their manifest and never types this crate's name.
//!
//! # What it is for
//!
//! A plugin has to export five `extern "C"` functions, store the host table, build a
//! typed argument reader for every native, and catch panics so a bug cannot unwind across
//! the boundary. None of that is interesting, all of it is easy to get subtly wrong, and
//! every author would write the same forty lines. This generates them.
//!
//! What an author writes:
//!
//! ```ignore
//! use hoxorion_sdk::prelude::*;
//!
//! struct Hello;
//!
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
//!     natives: [
//!         "Hello_Greet" => greet(AmxStr, AmxBuf),
//!     ],
//! }
//! ```
//!
//! The argument types are listed at the call site rather than read off the function.
//! Deliberately: it keeps the macro a plain declaration instead of a signature parser, so
//! a mistake produces an ordinary type error pointing at the author's own function rather
//! than something the macro invented.

use proc_macro::TokenStream;
use quote::{format_ident, quote};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Ident, LitStr, Token, Type};

/// One `"Name" => func(Type, Type)` entry.
struct NativeDecl {
    /// The name scripts call it by. A string, not an identifier, because Pawn names are
    /// not always valid Rust ones.
    script_name: LitStr,
    func: Ident,
    args: Punctuated<Type, Token![,]>,
}

impl Parse for NativeDecl {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let script_name: LitStr = input.parse()?;
        input.parse::<Token![=>]>()?;
        let func: Ident = input.parse()?;
        let args = if input.peek(syn::token::Paren) {
            let content;
            syn::parenthesized!(content in input);
            Punctuated::parse_terminated(&content)?
        } else {
            Punctuated::new()
        };
        Ok(Self {
            script_name,
            func,
            args,
        })
    }
}

/// The whole `hoxorion_plugin! { … }` body.
struct PluginDecl {
    plugin: Type,
    natives: Vec<NativeDecl>,
}

impl Parse for PluginDecl {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut plugin: Option<Type> = None;
        let mut natives: Vec<NativeDecl> = Vec::new();

        while !input.is_empty() {
            let key: Ident = input.parse()?;
            input.parse::<Token![:]>()?;
            match key.to_string().as_str() {
                "plugin" => plugin = Some(input.parse()?),
                "natives" => {
                    let content;
                    syn::bracketed!(content in input);
                    let list: Punctuated<NativeDecl, Token![,]> =
                        Punctuated::parse_terminated(&content)?;
                    natives = list.into_iter().collect();
                }
                other => {
                    return Err(syn::Error::new(
                        key.span(),
                        format!("unknown key `{other}` — expected `plugin` or `natives`"),
                    ));
                }
            }
            // A trailing comma is optional, so the last line can carry one like every
            // other Rust list.
            if input.peek(Token![,]) {
                input.parse::<Token![,]>()?;
            }
        }

        let plugin = plugin.ok_or_else(|| {
            syn::Error::new(
                proc_macro2::Span::call_site(),
                "missing `plugin: YourType` — the macro needs to know what to construct",
            )
        })?;
        Ok(Self { plugin, natives })
    }
}

/// Generates a plugin's `extern "C"` exports and native shims.
///
/// See the crate docs for the shape. Everything it emits is what an author would
/// otherwise write by hand, including the panic guards the SDK promises.
#[proc_macro]
pub fn hoxorion_plugin(input: TokenStream) -> TokenStream {
    let decl = syn::parse_macro_input!(input as PluginDecl);
    let plugin_ty = &decl.plugin;

    // One shim per native. Each builds the typed arguments, calls the author's function,
    // and catches any panic — a panic crossing `extern "C"` is undefined behaviour, so
    // this is not optional politeness.
    let mut shims = Vec::new();
    let mut registrations = Vec::new();
    for native in &decl.natives {
        let func = &native.func;
        let script_name = &native.script_name;
        let shim = format_ident!("__hoxorion_native_{}", func);

        // Each declared type becomes the matching reader. Anything else is a compile
        // error naming the type, rather than a silently wrong read.
        let reads: Vec<proc_macro2::TokenStream> = native
            .args
            .iter()
            .map(|ty| {
                let ty_str = quote!(#ty).to_string().replace(' ', "");
                let reader = match ty_str.as_str() {
                    "AmxStr" => quote!(next_string),
                    "AmxBuf" => quote!(next_buffer),
                    "AmxArray" => quote!(next_array),
                    "AmxRef" => quote!(next_ref),
                    "f32" => quote!(next_float),
                    "f64" => quote!(next_f64),
                    "bool" => quote!(next_bool),
                    "i32" => quote!(next_i32),
                    "Cell" | "i64" => quote!(next_int),
                    _ => {
                        return syn::Error::new_spanned(
                            ty,
                            "unsupported native argument type — use Cell, i64, i32, bool, f32, \
                             f64, AmxStr, AmxBuf, AmxArray or AmxRef",
                        )
                        .to_compile_error();
                    }
                };
                quote! { match __args.#reader() {
                    Some(v) => v,
                    None => return 0,
                } }
            })
            .collect();

        shims.push(quote! {
            extern "C" fn #shim(
                __amx: *mut ::hoxorion_sdk::Amx,
                __params: *const ::hoxorion_sdk::Cell,
            ) -> ::hoxorion_sdk::Cell {
                // A panic must not unwind into the server's interpreter, which is Rust
                // code holding live borrows of the machine. Caught here, reported, and
                // turned into 0 — the script sees a native that failed, not a dead server.
                let __result = ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| {
                    let __handle = unsafe { ::hoxorion_sdk::safe::Amx::from_raw(__amx) };
                    let mut __args = unsafe {
                        ::hoxorion_sdk::safe::Args::new(&__handle, __params)
                    };
                    #func(&__handle #(, #reads)*)
                }));
                match __result {
                    Ok(v) => v,
                    Err(_) => {
                        ::hoxorion_sdk::safe::log::error(concat!(
                            "native ", #script_name, " panicked; it returned 0"
                        ));
                        0
                    }
                }
            }
        });

        registrations.push(quote! {
            {
                let __name = ::std::ffi::CString::new(#script_name)
                    .expect("a native name cannot contain a NUL");
                __register_native(__amx, __name.as_ptr(), #shim);
            }
        });
    }

    let expanded = quote! {
        #(#shims)*

        /// The plugin instance. One per process, created at load.
        ///
        /// A `static` because the server's entry points are plain C functions with nowhere
        /// to carry state, and the plugin outlives every individual call.
        static __HOXORION_PLUGIN: ::std::sync::Mutex<Option<#plugin_ty>> =
            ::std::sync::Mutex::new(None);

        #[unsafe(no_mangle)]
        pub extern "C" fn hoxorion_plugin_abi_version() -> u32 {
            ::hoxorion_sdk::ABI_VERSION
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn hoxorion_plugin_load(host: *const ::hoxorion_sdk::HostApi) -> bool {
            let ok = ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| {
                if !unsafe { ::hoxorion_sdk::safe::set_host(host) } {
                    return false;
                }
                let Some(mut __slot) = ::hoxorion_sdk::safe::lock_plugin(&__HOXORION_PLUGIN) else {
                    return false;
                };
                let mut __plugin = <#plugin_ty as ::hoxorion_sdk::safe::Plugin>::new();
                ::hoxorion_sdk::safe::Plugin::on_load(&mut __plugin);
                *__slot = Some(__plugin);
                true
            }));
            ok.unwrap_or(false)
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn hoxorion_plugin_unload() {
            let _ = ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| {
                if let Some(mut __slot) = ::hoxorion_sdk::safe::lock_plugin(&__HOXORION_PLUGIN)
                    && let Some(__plugin) = __slot.as_mut()
                {
                    ::hoxorion_sdk::safe::Plugin::on_unload(__plugin);
                }
            }));
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn hoxorion_plugin_amx_load(__amx: *mut ::hoxorion_sdk::Amx) {
            let _ = ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| {
                let Some(__register_native) =
                    ::hoxorion_sdk::safe::host().and_then(|__h| __h.register_native())
                else {
                    return;
                };
                // Natives are registered BEFORE the callback, so a plugin's own
                // `on_script_load` can already call into the script it just extended.
                #(#registrations)*
                if let Some(mut __slot) = ::hoxorion_sdk::safe::lock_plugin(&__HOXORION_PLUGIN)
                    && let Some(__plugin) = __slot.as_mut()
                {
                    let __handle = unsafe { ::hoxorion_sdk::safe::Amx::from_raw(__amx) };
                    ::hoxorion_sdk::safe::Plugin::on_script_load(__plugin, &__handle);
                }
            }));
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn hoxorion_plugin_amx_unload(__amx: *mut ::hoxorion_sdk::Amx) {
            let _ = ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| {
                if let Some(mut __slot) = ::hoxorion_sdk::safe::lock_plugin(&__HOXORION_PLUGIN)
                    && let Some(__plugin) = __slot.as_mut()
                {
                    let __handle = unsafe { ::hoxorion_sdk::safe::Amx::from_raw(__amx) };
                    ::hoxorion_sdk::safe::Plugin::on_script_unload(__plugin, &__handle);
                }
            }));
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn hoxorion_plugin_tick() {
            let _ = ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| {
                if let Some(mut __slot) = ::hoxorion_sdk::safe::lock_plugin(&__HOXORION_PLUGIN)
                    && let Some(__plugin) = __slot.as_mut()
                {
                    ::hoxorion_sdk::safe::Plugin::on_tick(__plugin);
                }
            }));
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn hoxorion_plugin_player_connect(__player: i32) {
            let _ = ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| {
                if let Some(mut __slot) = ::hoxorion_sdk::safe::lock_plugin(&__HOXORION_PLUGIN)
                    && let Some(__plugin) = __slot.as_mut()
                {
                    ::hoxorion_sdk::safe::Plugin::on_player_connect(__plugin, __player);
                }
            }));
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn hoxorion_plugin_player_disconnect(__player: i32, __reason: i32) {
            let _ = ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| {
                if let Some(mut __slot) = ::hoxorion_sdk::safe::lock_plugin(&__HOXORION_PLUGIN)
                    && let Some(__plugin) = __slot.as_mut()
                {
                    ::hoxorion_sdk::safe::Plugin::on_player_disconnect(
                        __plugin,
                        __player,
                        ::hoxorion_sdk::safe::LeaveReason::from_code(__reason),
                    );
                }
            }));
        }

        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn hoxorion_plugin_event(
            __name: *const ::std::ffi::c_char,
            __args: *const ::hoxorion_sdk::Value,
            __count: u32,
        ) {
            let _ = ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| {
                if __name.is_null() {
                    return;
                }
                // SAFETY: the host passes a NUL-terminated name and `__count` values, all
                // valid for this call.
                let Ok(__name) = unsafe { ::std::ffi::CStr::from_ptr(__name) }.to_str() else {
                    return;
                };
                let __args = unsafe { ::hoxorion_sdk::safe::event_args(__args, __count) };
                if let Some(mut __slot) = ::hoxorion_sdk::safe::lock_plugin(&__HOXORION_PLUGIN)
                    && let Some(__plugin) = __slot.as_mut()
                {
                    ::hoxorion_sdk::safe::Plugin::on_event(__plugin, __name, &__args);
                }
            }));
        }
    };
    expanded.into()
}
