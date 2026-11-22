// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors
//
// The Hoxorion plugin contract, in C++ (C++17, header-only).
//
// A layer over plugin.h, which it includes: typed arguments, std::string and std::vector
// instead of raw buffers, and every exception caught at the boundary — one escaping into the
// server would be undefined behaviour. It plays the part the `safe` module plays for Rust.
//
//     #include <hoxorion/plugin.hpp>
//
//     struct Hello : hoxorion::Plugin {
//         void on_load() override { hoxorion::log::info("hello loaded"); }
//     };
//
//     HxCell greet(hoxorion::Amx &amx, hoxorion::Args &args) {
//         auto name = args.next_string();
//         auto out = args.next_buffer();
//         if (!name || !out) return 0;
//         out->write("Hello, " + *name + "!");
//         return static_cast<HxCell>(name->size());
//     }
//
//     HX_PLUGIN(Hello,
//         HX_NATIVE("Hello_Greet", greet))

#ifndef HOXORION_PLUGIN_HPP
#define HOXORION_PLUGIN_HPP

#include <hoxorion/plugin.h>

#include <cstdint>
#include <functional>
#include <initializer_list>
#include <memory>
#include <optional>
#include <string>
#include <string_view>
#include <vector>

namespace hoxorion {

/// The host table, stored by HX_PLUGIN when the server loads the plugin.
inline const HxHostApi *&host() {
    static const HxHostApi *table = nullptr;
    return table;
}

/// Log lines through the server's logger. Any thread.
namespace log {
inline void write(uint32_t level, const std::string &text) {
    if (const HxHostApi *h = host()) h->log(h->plugin, level, text.c_str());
}
inline void error(const std::string &text) { write(0, text); }
/// For `catch` blocks: it allocates nothing, so it cannot throw while an exception is being
/// handled — a throw there, inside a noexcept function, would end the server.
inline void error_literal(const char *text) noexcept {
    if (const HxHostApi *h = host()) h->log(h->plugin, 0, text);
}
inline void warn(const std::string &text) { write(1, text); }
inline void info(const std::string &text) { write(2, text); }
inline void debug(const std::string &text) { write(3, text); }
} // namespace log

/// What a call into a public or a native came back with.
struct CallResult {
    int32_t status = HX_CALL_FAILED; ///< HX_CALL_DONE, HX_CALL_MISSING or HX_CALL_FAILED
    HxCell value = 0;
    bool done() const { return status == HX_CALL_DONE; }
};

/// A loaded script. Valid only for the call it was handed to you in: keep its id(), not it.
class Amx {
public:
    explicit Amx(HxAmx *raw) : raw_(raw) {}
    HxAmx *raw() const { return raw_; }

    /// This script's id, to find it again with with_script().
    std::optional<int32_t> id() const {
        int32_t id = host()->script_id(raw_);
        return id >= 0 ? std::optional<int32_t>(id) : std::nullopt;
    }

    /// The width of this script's cells: 32 or 64.
    uint32_t cell_bits() const { return host()->cell_bits(raw_); }

    /// `value` as this script keeps a Float: — return it from a native whose result is one.
    HxCell float_cell(double value) const { return hx_float_to_cell(value, cell_bits()); }
    double cell_float(HxCell cell) const { return hx_cell_to_float(cell, cell_bits()); }

    std::optional<HxCell> get_cell(HxCell addr) const {
        HxCell out = 0;
        return host()->get_cell(raw_, addr, &out) ? std::optional<HxCell>(out) : std::nullopt;
    }
    bool set_cell(HxCell addr, HxCell value) const { return host()->set_cell(raw_, addr, value); }

    /// The string at `addr`: asked once at a small size, again at exactly its length if it
    /// did not fit.
    std::optional<std::string> get_string(HxCell addr) const {
        char first[256];
        int64_t whole = host()->get_string(raw_, addr, first, sizeof first);
        if (whole < 0) return std::nullopt;
        if (whole < static_cast<int64_t>(sizeof first)) return std::string(first, whole);
        std::string text(static_cast<size_t>(whole) + 1, '\0');
        if (host()->get_string(raw_, addr, text.data(), static_cast<uint32_t>(text.size())) != whole)
            return std::nullopt;
        text.resize(static_cast<size_t>(whole));
        return text;
    }

    /// Writes `text` at `addr`, in at most `max_cells` cells including the NUL.
    bool set_string(HxCell addr, const std::string &text, uint32_t max_cells) const {
        return host()->set_string(raw_, addr, text.c_str(), max_cells);
    }

    std::optional<std::vector<HxCell>> get_array(HxCell addr, uint32_t count) const {
        std::vector<HxCell> out(count);
        return host()->get_array(raw_, addr, out.data(), count)
                   ? std::optional<std::vector<HxCell>>(std::move(out))
                   : std::nullopt;
    }
    bool set_array(HxCell addr, const std::vector<HxCell> &values) const {
        return host()->set_array(raw_, addr, values.data(), static_cast<uint32_t>(values.size()));
    }

    /// Calls the public `name` with `args` (built with hx_cell, hx_string, hx_out_cell, …).
    CallResult call_public(const char *name, std::vector<HxValue> args = {}) const {
        CallResult r;
        r.status = host()->call_public(raw_, name, args.data(), static_cast<uint32_t>(args.size()),
                                       &r.value);
        return r;
    }

    /// Calls the native `name` as this script sees it — the whole server API is here.
    CallResult call_native(const char *name, std::vector<HxValue> args = {}) const {
        CallResult r;
        r.status = host()->call_native(raw_, name, args.data(), static_cast<uint32_t>(args.size()),
                                       &r.value);
        return r;
    }

private:
    HxAmx *raw_;
};

/// A buffer a script passed for a native to write a string into, with its declared size.
struct Buffer {
    Amx amx;
    HxCell addr;
    uint32_t cells;
    bool write(const std::string &text) const { return amx.set_string(addr, text, cells); }
};

/// An array a script passed, with its declared size.
struct Array {
    Amx amx;
    HxCell addr;
    uint32_t count;
    std::optional<std::vector<HxCell>> get() const { return amx.get_array(addr, count); }
    bool set(const std::vector<HxCell> &values) const {
        return values.size() <= count && amx.set_array(addr, values);
    }
};

/// A by-reference argument.
struct Ref {
    Amx amx;
    HxCell addr;
    std::optional<HxCell> get() const { return amx.get_cell(addr); }
    bool set(HxCell value) const { return amx.set_cell(addr, value); }
    std::optional<double> get_float() const {
        auto c = get();
        return c ? std::optional<double>(amx.cell_float(*c)) : std::nullopt;
    }
    bool set_float(double value) const { return set(amx.float_cell(value)); }
};

/// A native's arguments, read in signature order. Every read past the end is empty.
class Args {
public:
    Args(Amx amx, const HxCell *params)
        : amx_(amx), params_(params), count_(params && params[0] > 0 ? static_cast<size_t>(params[0]) : 0) {}

    size_t size() const { return count_; }
    std::optional<HxCell> cell(size_t index) const {
        return index < count_ ? std::optional<HxCell>(params_[index + 1]) : std::nullopt;
    }

    std::optional<HxCell> next_int() { return take(); }
    std::optional<bool> next_bool() {
        auto c = take();
        return c ? std::optional<bool>(*c != 0) : std::nullopt;
    }
    std::optional<double> next_float() {
        auto c = take();
        return c ? std::optional<double>(amx_.cell_float(*c)) : std::nullopt;
    }
    std::optional<std::string> next_string() {
        auto addr = take();
        return addr ? amx_.get_string(*addr) : std::nullopt;
    }
    std::optional<Buffer> next_buffer() {
        auto addr = take();
        if (!addr) return std::nullopt;
        HxCell size = take().value_or(0);
        return Buffer{amx_, *addr, size > 0 ? static_cast<uint32_t>(size) : 0};
    }
    std::optional<Array> next_array() {
        auto addr = take();
        if (!addr) return std::nullopt;
        HxCell size = take().value_or(0);
        return Array{amx_, *addr, size > 0 ? static_cast<uint32_t>(size) : 0};
    }
    std::optional<Ref> next_ref() {
        auto addr = take();
        return addr ? std::optional<Ref>(Ref{amx_, *addr}) : std::nullopt;
    }

private:
    std::optional<HxCell> take() {
        auto c = cell(next_);
        if (c) ++next_;
        return c;
    }
    Amx amx_;
    const HxCell *params_;
    size_t count_;
    size_t next_ = 0;
};

/// Runs `f` with the script `id`, if it is reachable now (from the tick, the player events or
/// a posted task, and not while that script is running). Returns whether it ran.
template <class F> bool with_script(int32_t id, F &&f) {
    HxAmx *raw = host() ? host()->script(id) : nullptr;
    if (!raw) return false;
    Amx amx(raw);
    f(amx);
    return true;
}

/// Runs `f` with every script reachable now.
template <class F> void each_script(F &&f) {
    if (!host()) return;
    uint32_t count = host()->script_count();
    for (uint32_t id = 0; id < count; ++id) with_script(static_cast<int32_t>(id), f);
}

/// Runs `task` on the script thread at the next tick. Any thread. False if refused, in which
/// case it never runs.
namespace detail {
/// Runs a boxed task once and frees it, whatever it throws.
inline void run_task(void *user) {
    std::unique_ptr<std::function<void()>> task(static_cast<std::function<void()> *>(user));
    try {
        (*task)();
    } catch (...) {
        log::error_literal("a posted task threw");
    }
}
} // namespace detail

inline bool post(std::function<void()> task) {
    if (!host()) return false;
    auto *boxed = new std::function<void()>(std::move(task));
    if (host()->post(detail::run_task, boxed)) return true;
    delete boxed;
    return false;
}

/// post(), run no sooner than `delay_ms` from now. Any thread.
inline bool post_after(uint32_t delay_ms, std::function<void()> task) {
    if (!host()) return false;
    auto *boxed = new std::function<void()>(std::move(task));
    if (host()->post_after(delay_ms, detail::run_task, boxed)) return true;
    delete boxed;
    return false;
}

/// An event's arguments, as on_event() gets them: integers and text, valid for the call.
class EventArgs {
public:
    EventArgs(const HxValue *args, uint32_t count) : args_(args), count_(args ? count : 0) {}
    size_t size() const { return count_; }
    /// Argument `i` as an integer, if it is one.
    std::optional<HxCell> integer(size_t i) const {
        return i < count_ && args_[i].kind == HX_VALUE_CELL ? std::optional<HxCell>(args_[i].cell) : std::nullopt;
    }
    /// Argument `i` as text, if it is some.
    std::optional<std::string_view> text(size_t i) const {
        if (i >= count_ || args_[i].kind != HX_VALUE_STRING || !args_[i].data) return std::nullopt;
        return std::string_view(static_cast<const char *>(args_[i].data), args_[i].len);
    }

private:
    const HxValue *args_;
    size_t count_;
};

/// What a plugin implements. Every method has a default.
struct Plugin {
    virtual ~Plugin() = default;
    virtual void on_load() {}
    virtual void on_unload() {}
    virtual void on_script_load(Amx &) {}
    virtual void on_script_unload(Amx &) {}
    virtual void on_tick() {}
    virtual void on_player_connect(int32_t) {}
    virtual void on_player_disconnect(int32_t, int32_t /* HX_LEAVE_* */) {}
    /// Any callback the server raises on the scripts, just before they get it. Only observes.
    virtual void on_event(std::string_view /* name */, const EventArgs &) {}
};

/// A native, as HX_NATIVE takes it.
using NativeImpl = HxCell (*)(Amx &, Args &);

/// The C function the server calls for native `F`: builds the arguments and catches anything
/// thrown, so the script sees a native that returned 0, not a dead server.
template <NativeImpl F> HxCell native_shim(HxAmx *raw, const HxCell *params) noexcept {
    try {
        Amx amx(raw);
        Args args(amx, params);
        return F(amx, args);
    } catch (...) {
        log::error_literal("a native threw; it returned 0");
        return 0;
    }
}

struct NativeEntry {
    const char *name;
    HxNativeFn func;
};

/// Runs `f`, swallowing anything it throws — every exported function goes through this.
/// `what` is logged as given, a literal, so reporting the exception allocates nothing.
template <class F> void guard(const char *what, F &&f) noexcept {
    try {
        f();
    } catch (...) {
        log::error_literal(what);
    }
}

} // namespace hoxorion

/// One native for HX_PLUGIN: its script name and the function.
#define HX_NATIVE(name, fn) ::hoxorion::NativeEntry{name, &::hoxorion::native_shim<fn>}

/// Generates the exports for plugin class `Type` and registers the natives that follow it.
/// A plugin with no natives uses HX_PLUGIN_WITHOUT_NATIVES(Type) instead.
#define HX_PLUGIN(Type, ...)                                                                   \
    static const ::hoxorion::NativeEntry hx_natives[] = {{nullptr, nullptr}, __VA_ARGS__};    \
    HX_PLUGIN_EXPORTS(Type)

/// HX_PLUGIN for a plugin that only listens (tick, players, posted work) and adds no native.
#define HX_PLUGIN_WITHOUT_NATIVES(Type)                                                        \
    static const ::hoxorion::NativeEntry hx_natives[] = {{nullptr, nullptr}};                 \
    HX_PLUGIN_EXPORTS(Type)

/// The exports themselves. Every one runs inside `guard`, so nothing thrown leaves it; the
/// first entry of `hx_natives` is an empty one, which is what lets the list be empty.
#define HX_PLUGIN_EXPORTS(Type)                                                                \
    static Type *hx_instance = nullptr;                                                        \
    extern "C" HX_EXPORT uint32_t hoxorion_plugin_abi_version(void) { return HX_ABI_VERSION; } \
    extern "C" HX_EXPORT bool hoxorion_plugin_load(const HxHostApi *h) {                       \
        if (!h || h->size < sizeof(HxHostApi)) return false;                                   \
        ::hoxorion::host() = h;                                                                \
        bool ok = false;                                                                       \
        ::hoxorion::guard("a plugin threw while loading", [&] {                                \
            hx_instance = new Type();                                                          \
            hx_instance->on_load();                                                            \
            ok = true;                                                                         \
        });                                                                                    \
        return ok;                                                                             \
    }                                                                                          \
    extern "C" HX_EXPORT void hoxorion_plugin_unload(void) {                                   \
        ::hoxorion::guard("a plugin threw while unloading", [] {                               \
            if (hx_instance) hx_instance->on_unload();                                         \
        });                                                                                    \
        delete hx_instance;                                                                    \
        hx_instance = nullptr;                                                                 \
    }                                                                                          \
    extern "C" HX_EXPORT void hoxorion_plugin_amx_load(HxAmx *raw) {                           \
        ::hoxorion::guard("a plugin threw as a script loaded", [&] {                           \
            for (const auto &n : hx_natives)                                                   \
                if (n.name) ::hoxorion::host()->register_native(raw, n.name, n.func);          \
            ::hoxorion::Amx amx(raw);                                                          \
            if (hx_instance) hx_instance->on_script_load(amx);                                 \
        });                                                                                    \
    }                                                                                          \
    extern "C" HX_EXPORT void hoxorion_plugin_amx_unload(HxAmx *raw) {                         \
        ::hoxorion::guard("a plugin threw as a script unloaded", [&] {                         \
            ::hoxorion::Amx amx(raw);                                                          \
            if (hx_instance) hx_instance->on_script_unload(amx);                               \
        });                                                                                    \
    }                                                                                          \
    extern "C" HX_EXPORT void hoxorion_plugin_tick(void) {                                     \
        ::hoxorion::guard("a plugin threw in its tick", [] {                                   \
            if (hx_instance) hx_instance->on_tick();                                           \
        });                                                                                    \
    }                                                                                          \
    extern "C" HX_EXPORT void hoxorion_plugin_player_connect(int32_t player) {                 \
        ::hoxorion::guard("a plugin threw as a player joined", [&] {                           \
            if (hx_instance) hx_instance->on_player_connect(player);                           \
        });                                                                                    \
    }                                                                                          \
    extern "C" HX_EXPORT void hoxorion_plugin_player_disconnect(int32_t player, int32_t reason) { \
        ::hoxorion::guard("a plugin threw as a player left", [&] {                             \
            if (hx_instance) hx_instance->on_player_disconnect(player, reason);                \
        });                                                                                    \
    }                                                                                          \
    extern "C" HX_EXPORT void hoxorion_plugin_event(const char *name, const HxValue *args,    \
                                                    uint32_t count) {                          \
        ::hoxorion::guard("a plugin threw hearing an event", [&] {                             \
            if (hx_instance && name)                                                           \
                hx_instance->on_event(name, ::hoxorion::EventArgs(args, count));               \
        });                                                                                    \
    }

#endif // HOXORION_PLUGIN_HPP
