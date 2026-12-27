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
//! #[native("Hello_Greet")]
//! fn greet(_amx: &Amx, name: AmxStr, out: AmxBuf) -> usize {
//!     out.write(&format!("Hello, {name}!"))
//! }
//!
//! hoxorion_plugin! {
//!     plugin: Hello,
//!     natives: [greet],
//! }
//! ```
//!
//! `#[native]` reads the arguments off the function's own signature: each type says how it
//! is read (`FromArg`) and the return type how it goes back (`IntoReturn`). A type that is
//! neither is an ordinary trait error pointing at the author's own function.

use proc_macro::TokenStream;
use quote::{format_ident, quote};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Ident, LitStr, Token, Type};

/// The whole `hoxorion_plugin! { … }` body.
struct PluginDecl {
    plugin: Type,
    natives: Vec<syn::Path>,
    callbacks: Vec<syn::Path>,
}

impl Parse for PluginDecl {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut plugin: Option<Type> = None;
        let mut natives: Vec<syn::Path> = Vec::new();
        let mut callbacks: Vec<syn::Path> = Vec::new();

        while !input.is_empty() {
            let key: Ident = input.parse()?;
            input.parse::<Token![:]>()?;
            match key.to_string().as_str() {
                "plugin" => plugin = Some(input.parse()?),
                "natives" => {
                    let content;
                    syn::bracketed!(content in input);
                    let list: Punctuated<syn::Path, Token![,]> =
                        Punctuated::parse_terminated(&content)?;
                    natives = list.into_iter().collect();
                }
                "callbacks" => {
                    let content;
                    syn::bracketed!(content in input);
                    let list: Punctuated<syn::Path, Token![,]> =
                        Punctuated::parse_terminated(&content)?;
                    callbacks = list.into_iter().collect();
                }
                other => {
                    return Err(syn::Error::new(
                        key.span(),
                        format!(
                            "unknown key `{other}` — expected `plugin`, `natives` or `callbacks`"
                        ),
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
        Ok(Self {
            plugin,
            natives,
            callbacks,
        })
    }
}

/// The names `#[native]` gives what it writes beside the function `func`.
fn companions(func: &Ident) -> (Ident, Ident) {
    (
        format_ident!("__hoxorion_native_{}", func),
        format_ident!("__HOXORION_NATIVE_{}", func),
    )
}

/// `path` with its last segment replaced by `last`: a native in a module, `chat::greet`,
/// has its companions there too.
fn sibling(path: &syn::Path, last: Ident) -> syn::Path {
    let mut out = path.clone();
    if let Some(seg) = out.segments.last_mut() {
        seg.ident = last;
        seg.arguments = syn::PathArguments::None;
    }
    out
}

/// The documentation comment of an item, lines joined by `\n`.
fn doc_of(attrs: &[syn::Attribute]) -> String {
    let mut lines = Vec::new();
    for attr in attrs {
        if let syn::Meta::NameValue(nv) = &attr.meta
            && nv.path.is_ident("doc")
            && let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(text),
                ..
            }) = &nv.value
        {
            let line = text.value();
            lines.push(line.strip_prefix(' ').unwrap_or(&line).to_owned());
        }
    }
    lines.join("\n")
}

/// The name of a parameter, or empty for a pattern that is not a plain name.
fn param_of(t: &syn::PatType) -> String {
    match &*t.pat {
        syn::Pat::Ident(i) => i.ident.to_string(),
        _ => String::new(),
    }
}

/// Makes a function a native: `#[native("Pawn_Name")]`.
///
/// The function may take `&Amx` first (the calling script), then any arguments whose types
/// implement `FromArg`, and return anything implementing `IntoReturn`. Beside it this writes
/// the `extern "C"` entry the server calls — reading each argument, catching a panic,
/// logging a missing argument with the script's line — and the native's description for the
/// plugin's include. List the function in `hoxorion_plugin!`'s `natives`.
#[proc_macro_attribute]
pub fn native(attr: TokenStream, item: TokenStream) -> TokenStream {
    let name = syn::parse_macro_input!(attr as LitStr);
    let func = syn::parse_macro_input!(item as syn::ItemFn);
    let ident = &func.sig.ident;
    let (shim, descriptor) = companions(ident);

    let mut inputs = func.sig.inputs.iter().peekable();
    // A first parameter that is a reference is the script; everything else is an argument.
    let takes_amx = matches!(
        inputs.peek(),
        Some(syn::FnArg::Typed(t)) if matches!(*t.ty, Type::Reference(_))
    );
    if takes_amx {
        inputs.next();
    }
    let mut types = Vec::new();
    let mut params = Vec::new();
    for input in inputs {
        match input {
            syn::FnArg::Typed(t) => {
                types.push((*t.ty).clone());
                params.push(param_of(t));
            }
            syn::FnArg::Receiver(r) => {
                return syn::Error::new_spanned(r, "a native is a plain function, not a method")
                    .to_compile_error()
                    .into();
            }
        }
    }
    let reads = types.iter().enumerate().map(|(i, ty)| {
        let position = i + 1;
        let var = format_ident!("__a{}", position);
        quote! {
            let #var = match <#ty as ::hoxorion_sdk::safe::FromArg>::read(&mut __args) {
                Some(v) => v,
                None => {
                    ::hoxorion_sdk::safe::missing_argument(&__handle, #name, #position);
                    return 0;
                }
            };
        }
    });
    let vars: Vec<Ident> = (1..=types.len())
        .map(|i| format_ident!("__a{}", i))
        .collect();
    let call = if takes_amx {
        quote!(#ident(&__handle #(, #vars)*))
    } else {
        quote!(#ident(#(#vars),*))
    };
    let kinds = types
        .iter()
        .map(|ty| quote!(<#ty as ::hoxorion_sdk::safe::FromArg>::KIND));
    let vis = &func.vis;
    let doc = doc_of(&func.attrs);

    quote! {
        #func

        #[doc(hidden)]
        #[allow(non_upper_case_globals)]
        #vis const #descriptor: ::hoxorion_sdk::include::Native = ::hoxorion_sdk::include::Native {
            name: #name,
            args: &[#(#kinds),*],
            params: &[#(#params),*],
            doc: #doc,
        };

        #[doc(hidden)]
        #vis extern "C" fn #shim(
            __amx: *mut ::hoxorion_sdk::Amx,
            __params: *const ::hoxorion_sdk::Cell,
        ) -> ::hoxorion_sdk::Cell {
            // A panic must not unwind into the server's interpreter, which is Rust code
            // holding live borrows of the machine. Caught here, reported, and turned into 0 —
            // the script sees a native that failed, not a dead server.
            let __in_native = ::hoxorion_sdk::safe::enter_native(__amx);
            // Dropped first, while the native is still marked as running, so a slow one is
            // reported with where the script called it.
            let __timed = ::hoxorion_sdk::safe::time_native(#name);
            let __result = ::hoxorion_sdk::safe::catch(|| {
                let __handle = unsafe { ::hoxorion_sdk::safe::Amx::from_raw(__amx) };
                let mut __args = unsafe { ::hoxorion_sdk::safe::Args::new(&__handle, __params) };
                #(#reads)*
                ::hoxorion_sdk::safe::IntoReturn::into_cell(#call, &__handle, #name)
            });
            match __result {
                Ok(v) => v,
                Err(__message) => {
                    ::hoxorion_sdk::safe::log::error(
                        &::hoxorion_sdk::safe::native_panic_text(#name, &__message),
                    );
                    0
                }
            }
        }
    }
    .into()
}

/// Declares a callback the plugin calls on the scripts: `#[callback("OnPawnName")]` on a
/// function with no body of its own.
///
/// ```ignore
/// /// The slow work finished.
/// #[callback("OnHelloDone")]
/// fn hello_done(value: i64, label: &str) {}
/// ```
///
/// becomes `hello_done(amx, value, label)`, which calls `OnHelloDone` on that script, and
/// `hello_done_all(value, label)`, which calls it on every script reachable now — each
/// argument laid out by its type (`ToArg`). List the function in `hoxorion_plugin!`'s
/// `callbacks`, and the plugin's include gets its `forward`, with its documentation.
#[proc_macro_attribute]
pub fn callback(attr: TokenStream, item: TokenStream) -> TokenStream {
    let name = syn::parse_macro_input!(attr as LitStr);
    let func = syn::parse_macro_input!(item as syn::ItemFn);
    if !func.block.stmts.is_empty() {
        return syn::Error::new_spanned(&func.block, "a callback has no body: the macro writes it")
            .to_compile_error()
            .into();
    }
    let ident = &func.sig.ident;
    let all = format_ident!("{}_all", ident);
    let descriptor = format_ident!("__HOXORION_CALLBACK_{}", ident);
    let mut args = Vec::new();
    let mut types = Vec::new();
    let mut params = Vec::new();
    for input in &func.sig.inputs {
        match input {
            syn::FnArg::Typed(t) => {
                args.push(t.clone());
                types.push((*t.ty).clone());
                params.push(param_of(t));
            }
            syn::FnArg::Receiver(r) => {
                return syn::Error::new_spanned(r, "a callback is a plain function, not a method")
                    .to_compile_error()
                    .into();
            }
        }
    }
    let vars: Vec<&syn::Pat> = args.iter().map(|a| &*a.pat).collect();
    let values = quote!(&mut [#(::hoxorion_sdk::safe::ToArg::to_value(&#vars)),*]);
    let kinds = types
        .iter()
        .map(|ty| quote!(<#ty as ::hoxorion_sdk::safe::ToArg>::KIND));
    let vis = &func.vis;
    let attrs = &func.attrs;
    let doc = doc_of(attrs);
    quote! {
        #(#attrs)*
        ///
        #[doc = concat!("Calls `", #name, "` on `amx`: `Ok(None)` when the script does not define it.")]
        #vis fn #ident(
            amx: &::hoxorion_sdk::safe::Amx,
            #(#args),*
        ) -> ::core::result::Result<::core::option::Option<::hoxorion_sdk::Cell>, ::hoxorion_sdk::safe::CallError> {
            amx.call_public(#name, #values)
        }

        #[doc = concat!("Calls `", #name, "` on every script reachable now; what each that has it returned.")]
        #vis fn #all(#(#args),*) -> ::std::vec::Vec<::hoxorion_sdk::Cell> {
            ::hoxorion_sdk::safe::call_everywhere(#name, #values)
        }

        #[doc(hidden)]
        #[allow(non_upper_case_globals)]
        #vis const #descriptor: ::hoxorion_sdk::include::Callback = ::hoxorion_sdk::include::Callback {
            name: #name,
            args: &[#(#kinds),*],
            params: &[#(#params),*],
            doc: #doc,
        };
    }
    .into()
}

/// Generates a plugin's `extern "C"` exports and registers its natives.
///
/// See the crate docs for the shape. Everything it emits is what an author would
/// otherwise write by hand, including the panic guards the SDK promises.
#[proc_macro]
pub fn hoxorion_plugin(input: TokenStream) -> TokenStream {
    let decl = syn::parse_macro_input!(input as PluginDecl);
    let plugin_ty = &decl.plugin;

    let mut registrations = Vec::new();
    let mut listed = Vec::new();
    for path in &decl.natives {
        let Some(last) = path.segments.last() else {
            continue;
        };
        let (shim, descriptor) = companions(&last.ident);
        let shim = sibling(path, shim);
        let descriptor = sibling(path, descriptor);
        listed.push(quote!(#descriptor));
        registrations.push(quote! {
            {
                let __name = ::std::ffi::CString::new(#descriptor.name)
                    .expect("a native name cannot contain a NUL");
                __register_native(__amx, __name.as_ptr(), #shim);
            }
        });
    }

    let callbacks: Vec<syn::Path> = decl
        .callbacks
        .iter()
        .filter_map(|path| {
            let last = path.segments.last()?;
            Some(sibling(
                path,
                format_ident!("__HOXORION_CALLBACK_{}", last.ident),
            ))
        })
        .collect();

    let expanded = quote! {
        /// Every callback this plugin calls on the scripts, for the `forward`s of its include.
        #[allow(dead_code)]
        pub const HOXORION_CALLBACKS: &[::hoxorion_sdk::include::Callback] = &[#(#callbacks),*];

        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn hoxorion_plugin_callbacks(
            count: *mut u32,
        ) -> *const ::hoxorion_sdk::NativeInfo {
            static TABLE: ::std::sync::OnceLock<::hoxorion_sdk::safe::NativeTable> =
                ::std::sync::OnceLock::new();
            let table = TABLE.get_or_init(|| ::hoxorion_sdk::safe::NativeTable::new(HOXORION_CALLBACKS));
            unsafe { table.export(count) }
        }

        /// Every native this plugin registers, with the types it reads: write its include
        /// with `hoxorion_sdk::include::declarations`, or check one kept by hand with
        /// `hoxorion_sdk::include::compare`.
        #[allow(dead_code)]
        pub const HOXORION_NATIVES: &[::hoxorion_sdk::include::Native] = &[#(#listed),*];

        /// The plugin instance. One per process, created at load.
        ///
        /// A `static` because the server's entry points are plain C functions with nowhere
        /// to carry state, and the plugin outlives every individual call.
        static __HOXORION_PLUGIN: ::std::sync::Mutex<Option<#plugin_ty>> =
            ::std::sync::Mutex::new(None);

        impl ::hoxorion_sdk::safe::Instance for #plugin_ty {
            fn __slot() -> &'static ::std::sync::Mutex<Option<Self>> {
                &__HOXORION_PLUGIN
            }
        }

        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn hoxorion_plugin_natives(
            count: *mut u32,
        ) -> *const ::hoxorion_sdk::NativeInfo {
            static TABLE: ::std::sync::OnceLock<::hoxorion_sdk::safe::NativeTable> =
                ::std::sync::OnceLock::new();
            let table = TABLE.get_or_init(|| ::hoxorion_sdk::safe::NativeTable::new(HOXORION_NATIVES));
            unsafe { table.export(count) }
        }

        /// Who this plugin is, from its own `Cargo.toml`: the server writes it in the log
        /// when the plugin loads.
        #[unsafe(no_mangle)]
        pub extern "C" fn hoxorion_plugin_info() -> *const ::hoxorion_sdk::PluginInfo {
            static INFO: ::hoxorion_sdk::PluginInfo = ::hoxorion_sdk::PluginInfo {
                name: concat!(env!("CARGO_PKG_NAME"), "\0").as_ptr().cast(),
                version: concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr().cast(),
                sdk_version: ::hoxorion_sdk::__VERSION_C.as_ptr().cast(),
                repository: concat!(env!("CARGO_PKG_REPOSITORY"), "\0").as_ptr().cast(),
                authors: concat!(env!("CARGO_PKG_AUTHORS"), "\0").as_ptr().cast(),
            };
            &INFO
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn hoxorion_plugin_abi_version() -> u32 {
            ::hoxorion_sdk::ABI_VERSION
        }

        #[unsafe(no_mangle)]
        // The server's entry point: the pointer is the server's promise, checked before use.
        #[allow(clippy::not_unsafe_ptr_arg_deref)]
        pub extern "C" fn hoxorion_plugin_load(host: *const ::hoxorion_sdk::HostApi) -> bool {
            let ok = ::hoxorion_sdk::safe::catch_logged("hoxorion_plugin_load", || {
                if !unsafe { ::hoxorion_sdk::safe::set_host(host) } {
                    return false;
                }
                ::hoxorion_sdk::safe::log::install_bridge();
                ::hoxorion_sdk::safe::set_identity(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
                ::hoxorion_sdk::safe::log::apply_env(env!("CARGO_PKG_NAME"));
                let Some(mut __slot) = ::hoxorion_sdk::safe::lock_plugin(&__HOXORION_PLUGIN) else {
                    return false;
                };
                let mut __plugin = <#plugin_ty as ::hoxorion_sdk::safe::Plugin>::new();
                ::hoxorion_sdk::safe::Plugin::on_load(&mut __plugin);
                *__slot = Some(__plugin);
                true
            });
            ok.unwrap_or(false)
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn hoxorion_plugin_unload() {
            let _ = ::hoxorion_sdk::safe::catch_logged("hoxorion_plugin_unload", || {
                if let Some(mut __slot) = ::hoxorion_sdk::safe::lock_plugin(&__HOXORION_PLUGIN)
                    && let Some(__plugin) = __slot.as_mut()
                {
                    ::hoxorion_sdk::safe::Plugin::on_unload(__plugin);
                }
                ::hoxorion_sdk::safe::before_unload();
            });
        }

        #[unsafe(no_mangle)]
        // The server's entry point: the pointer is the server's promise, checked before use.
        #[allow(clippy::not_unsafe_ptr_arg_deref)]
        pub extern "C" fn hoxorion_plugin_amx_load(__amx: *mut ::hoxorion_sdk::Amx) {
            let _ = ::hoxorion_sdk::safe::catch_logged("hoxorion_plugin_amx_load", || {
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
            });
        }

        #[unsafe(no_mangle)]
        // The server's entry point: the pointer is the server's promise, checked before use.
        #[allow(clippy::not_unsafe_ptr_arg_deref)]
        pub extern "C" fn hoxorion_plugin_amx_unload(__amx: *mut ::hoxorion_sdk::Amx) {
            let _ = ::hoxorion_sdk::safe::catch_logged("hoxorion_plugin_amx_unload", || {
                if let Some(mut __slot) = ::hoxorion_sdk::safe::lock_plugin(&__HOXORION_PLUGIN)
                    && let Some(__plugin) = __slot.as_mut()
                {
                    let __handle = unsafe { ::hoxorion_sdk::safe::Amx::from_raw(__amx) };
                    ::hoxorion_sdk::safe::Plugin::on_script_unload(__plugin, &__handle);
                }
            });
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn hoxorion_plugin_tick() {
            let _ = ::hoxorion_sdk::safe::catch_logged("hoxorion_plugin_tick", || {
                if let Some(mut __slot) = ::hoxorion_sdk::safe::lock_plugin(&__HOXORION_PLUGIN)
                    && let Some(__plugin) = __slot.as_mut()
                {
                    ::hoxorion_sdk::safe::Plugin::on_tick(__plugin);
                }
            });
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn hoxorion_plugin_player_connect(__player: i32) {
            let _ = ::hoxorion_sdk::safe::catch_logged("hoxorion_plugin_player_connect", || {
                if let Some(mut __slot) = ::hoxorion_sdk::safe::lock_plugin(&__HOXORION_PLUGIN)
                    && let Some(__plugin) = __slot.as_mut()
                {
                    ::hoxorion_sdk::safe::Plugin::on_player_connect(__plugin, __player);
                }
            });
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn hoxorion_plugin_player_disconnect(__player: i32, __reason: i32) {
            let _ = ::hoxorion_sdk::safe::catch_logged("hoxorion_plugin_player_disconnect", || {
                if let Some(mut __slot) = ::hoxorion_sdk::safe::lock_plugin(&__HOXORION_PLUGIN)
                    && let Some(__plugin) = __slot.as_mut()
                {
                    ::hoxorion_sdk::safe::Plugin::on_player_disconnect(
                        __plugin,
                        __player,
                        ::hoxorion_sdk::safe::LeaveReason::from_code(__reason),
                    );
                }
            });
        }

        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn hoxorion_plugin_filter(
            __name: *const ::std::ffi::c_char,
            __args: *const ::hoxorion_sdk::Value,
            __count: u32,
        ) -> bool {
            // Anything wrong here lets the event through: a broken filter must not silence
            // the server.
            ::hoxorion_sdk::safe::catch_logged("hoxorion_plugin_filter", || {
                if __name.is_null() {
                    return true;
                }
                // SAFETY: as for `hoxorion_plugin_event`.
                let Ok(__name) = unsafe { ::std::ffi::CStr::from_ptr(__name) }.to_str() else {
                    return true;
                };
                let __args = unsafe { ::hoxorion_sdk::safe::event_args(__args, __count) };
                match ::hoxorion_sdk::safe::lock_plugin(&__HOXORION_PLUGIN) {
                    Some(mut __slot) => match __slot.as_mut() {
                        Some(__plugin) => ::hoxorion_sdk::safe::Plugin::allow_event(__plugin, __name, &__args),
                        None => true,
                    },
                    None => true,
                }
            })
            .unwrap_or(true)
        }

        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn hoxorion_plugin_event(
            __name: *const ::std::ffi::c_char,
            __args: *const ::hoxorion_sdk::Value,
            __count: u32,
        ) {
            let _ = ::hoxorion_sdk::safe::catch_logged("hoxorion_plugin_event", || {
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
            });
        }
    };
    expanded.into()
}
