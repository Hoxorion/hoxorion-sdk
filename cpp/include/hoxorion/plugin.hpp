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
//     // Arguments and result read off the signature.
//     size_t greet(const std::string &name, hoxorion::Buffer out) {
//         out.write("Hello, " + name + "!");
//         return name.size();
//     }
//
//     HxCell divide(HxCell a, HxCell b) {
//         if (b == 0) throw hoxorion::Error("cannot divide by zero"); // logged with the line
//         return a / b;
//     }
//
//     HX_PLUGIN(Hello,
//         HX_NATIVE("Hello_Greet", greet),
//         HX_NATIVE("Hello_Divide", divide))

#ifndef HOXORION_PLUGIN_HPP
#define HOXORION_PLUGIN_HPP

#include <hoxorion/plugin.h>

#include <array>
#include <cctype>
#include <chrono>
#include <unordered_map>
#include <cstdlib>
#include <atomic>
#include <cstdint>
#include <cstdio>
#include <ctime>
#include <exception>
#include <filesystem>
#include <fstream>
#include <functional>
#include <mutex>
#include <stdexcept>
#include <tuple>
#include <type_traits>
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
/// How much a plugin says: each level includes the ones above it.
enum class Level : uint32_t { Error = 0, Warn = 1, Info = 2, Debug = 3 };

namespace detail {
inline std::atomic<uint32_t> &level() {
    static std::atomic<uint32_t> value{3};
    return value;
}

/// The plugin's own file: rotated by size, written under a lock (any thread logs).
struct File {
    std::mutex lock;
    std::filesystem::path path;
    uint64_t rotate_at = 0;
    uint32_t keep = 0;
    std::ofstream out;
    uint64_t size = 0;
};
inline File &file() {
    static File f;
    return f;
}

inline std::string utc(std::time_t now) {
    int64_t secs = static_cast<int64_t>(now);
    int64_t days = secs / 86400, rest = secs % 86400;
    if (rest < 0) {
        rest += 86400;
        days -= 1;
    }
    int64_t z = days + 719468;
    int64_t era = (z >= 0 ? z : z - 146096) / 146097;
    int64_t doe = z - era * 146097;
    int64_t yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    int64_t doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    int64_t mp = (5 * doy + 2) / 153;
    int64_t day = doy - (153 * mp + 2) / 5 + 1;
    int64_t month = mp < 10 ? mp + 3 : mp - 9;
    int64_t year = yoe + era * 400 + (month <= 2);
    char out[20];
    std::snprintf(out, sizeof out, "%04d-%02d-%02d %02d:%02d:%02d", static_cast<int>(year),
                  static_cast<int>(month), static_cast<int>(day), static_cast<int>(rest / 3600),
                  static_cast<int>(rest / 60 % 60), static_cast<int>(rest % 60));
    return out;
}

inline std::filesystem::path numbered(const std::filesystem::path &p, uint32_t n) {
    return std::filesystem::path(p.string() + "." + std::to_string(n));
}

/// Writes one line to the file, if one is open. False when that failed (it is closed then).
inline bool to_file(uint32_t level, const std::string &text) {
    static const char *const names[] = {"ERROR", "WARN", "INFO", "DEBUG"};
    File &f = file();
    std::lock_guard<std::mutex> held(f.lock);
    if (!f.out.is_open()) return true;
    std::string line = "[" + utc(std::time(nullptr)) + "] [" + names[level > 3 ? 3 : level] +
                       "] " + text + "\n";
    std::error_code ec;
    if (f.size > 0 && f.size + line.size() > f.rotate_at) {
        f.out.close();
        if (f.keep == 0) {
            f.out.open(f.path, std::ios::binary | std::ios::trunc);
        } else {
            std::filesystem::remove(numbered(f.path, f.keep), ec);
            for (uint32_t n = f.keep; n-- > 1;)
                std::filesystem::rename(numbered(f.path, n), numbered(f.path, n + 1), ec);
            std::filesystem::rename(f.path, numbered(f.path, 1), ec);
            f.out.open(f.path, std::ios::binary | std::ios::app);
        }
        f.size = 0;
    }
    f.out << line;
    f.out.flush();
    if (!f.out) {
        f.out.close();
        return false;
    }
    f.size += line.size();
    return true;
}
} // namespace detail

inline void set_level(Level level) { detail::level() = static_cast<uint32_t>(level); }
inline Level level() { return static_cast<Level>(detail::level().load()); }

/// Also writes every line to a file of the plugin's own, rotated past `rotate_at` bytes into
/// `path.1`, `path.2`… keeping `keep` of them (0: the file starts over), with UTC times — the
/// The level from HOXORION_PLUGIN_LOG (`mysql=debug,*=warn`), as the Rust SDK reads it at
/// load: call it in on_load with the plugin's name. A word that is not a level changes nothing.
inline void apply_env(std::string_view plugin);

/// Rust SDK's `log::to_file`. Creates the directory. False if the file cannot be opened.
inline bool to_file(const std::string &path, uint64_t rotate_at = 10u << 20, uint32_t keep = 5) {
    detail::File &f = detail::file();
    std::lock_guard<std::mutex> held(f.lock);
    std::error_code ec;
    std::filesystem::path p(path);
    if (p.has_parent_path()) std::filesystem::create_directories(p.parent_path(), ec);
    f.out.close();
    f.out.open(p, std::ios::binary | std::ios::app);
    if (!f.out.is_open()) return false;
    f.path = p;
    f.rotate_at = rotate_at < 4096 ? 4096 : rotate_at;
    f.keep = keep;
    auto size = std::filesystem::file_size(p, ec);
    f.size = ec ? 0 : size;
    return true;
}

/// Stops writing the plugin's file.
inline void stop_file() {
    detail::File &f = detail::file();
    std::lock_guard<std::mutex> held(f.lock);
    f.out.close();
}

inline void write(uint32_t level, const std::string &text) {
    if (level > detail::level().load()) return;
    const HxHostApi *h = host();
    if (!detail::to_file(level, text) && h)
        h->log(h->plugin, 0, "the plugin's log file stopped being written");
    if (h) h->log(h->plugin, level, text.c_str());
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

/// Writes `text` at `level`, at most once per `every` for the same `key`; the lines in between
/// are counted, and the next one written says how many were held back. For what can repeat at
/// every tick (a lost connection, a full queue) without flooding the log. Any thread.
inline void throttled(Level level, const std::string &key, std::chrono::milliseconds every,
                      const std::string &text) {
    if (static_cast<uint32_t>(level) > detail::level().load()) return;
    struct Seen {
        std::chrono::steady_clock::time_point last;
        uint64_t held;
    };
    static std::mutex lock;
    static std::unordered_map<std::string, Seen> seen;
    auto now = std::chrono::steady_clock::now();
    uint64_t held = 0;
    {
        std::lock_guard<std::mutex> g(lock);
        auto it = seen.find(key);
        if (it != seen.end() && now - it->second.last < every) {
            ++it->second.held;
            return;
        }
        if (it != seen.end()) {
            held = it->second.held;
            it->second = Seen{now, 0};
        } else {
            if (seen.size() >= 1024) {
                auto oldest = seen.begin();
                for (auto i = seen.begin(); i != seen.end(); ++i)
                    if (i->second.last < oldest->second.last) oldest = i;
                seen.erase(oldest);
            }
            seen.emplace(key, Seen{now, 0});
        }
    }
    write(static_cast<uint32_t>(level),
          held ? text + " (" + std::to_string(held) + " more like it held back)" : text);
}
inline void apply_env(std::string_view plugin) {
    const char *raw = std::getenv("HOXORION_PLUGIN_LOG");
    if (!raw) return;
    auto lower = [](std::string t) {
        for (auto &c : t) c = static_cast<char>(std::tolower(static_cast<unsigned char>(c)));
        return t;
    };
    auto trim = [](std::string_view t) {
        while (!t.empty() && t.front() == ' ') t.remove_prefix(1);
        while (!t.empty() && t.back() == ' ') t.remove_suffix(1);
        return t;
    };
    std::string_view value(raw), chosen;
    bool own = false;
    while (!value.empty()) {
        auto comma = value.find(',');
        auto entry = trim(value.substr(0, comma));
        value = comma == std::string_view::npos ? std::string_view() : value.substr(comma + 1);
        auto eq = entry.find('=');
        auto name = eq == std::string_view::npos ? std::string_view("*") : trim(entry.substr(0, eq));
        auto word = eq == std::string_view::npos ? entry : trim(entry.substr(eq + 1));
        if (lower(std::string(name)) == lower(std::string(plugin))) {
            chosen = word;
            own = true;
        } else if (name == "*" && !own) {
            chosen = word;
        }
    }
    if (chosen.empty()) return;
    auto w = lower(std::string(chosen));
    if (w == "error") set_level(Level::Error);
    else if (w == "warn" || w == "warning") set_level(Level::Warn);
    else if (w == "info") set_level(Level::Info);
    else if (w == "debug" || w == "trace") set_level(Level::Debug);
    else warn("HOXORION_PLUGIN_LOG: `" + std::string(chosen) + "` is not a level; unchanged");
}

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

    /// From inside a native: where the script called it, one line each — the native, then
    /// function, file and line (with -d3), then each caller. Empty outside a native or with
    /// a server without this call.
    std::vector<std::string> caller() const {
        std::vector<std::string> lines;
        if (!HX_HAS(host(), caller)) return lines;
        char first[1024];
        int64_t whole = host()->caller(raw_, first, sizeof first);
        if (whole <= 0) return lines;
        std::string text;
        if (whole < static_cast<int64_t>(sizeof first)) {
            text.assign(first, static_cast<size_t>(whole));
        } else {
            text.assign(static_cast<size_t>(whole) + 1, '\0');
            if (host()->caller(raw_, text.data(), static_cast<uint32_t>(text.size())) != whole)
                return lines;
            text.resize(static_cast<size_t>(whole));
        }
        size_t start = 0;
        while (start <= text.size()) {
            size_t end = text.find('\n', start);
            if (end == std::string::npos) end = text.size();
            lines.push_back(text.substr(start, end - start));
            start = end + 1;
        }
        return lines;
    }

    /// "function (file:line)" of a code offset (HxRegisters::cip); empty without debug
    /// information or on a server without this call.
    std::string locate(HxCell cip) const {
        if (!HX_HAS(host(), locate)) return {};
        char first[512];
        int64_t whole = host()->locate(raw_, cip, first, sizeof first);
        if (whole <= 0) return {};
        if (whole < static_cast<int64_t>(sizeof first)) return std::string(first, static_cast<size_t>(whole));
        std::string text(static_cast<size_t>(whole) + 1, '\0');
        host()->locate(raw_, cip, text.data(), static_cast<uint32_t>(text.size()));
        text.resize(static_cast<size_t>(whole));
        return text;
    }

    /// A hook add_debug_hook() gave; hand it back to remove_debug_hook().
    struct DebugHook {
        void *user;
        HxDebugHookFn hook; // the pointer given to the server, given back as it was
    };
    using HookFn = std::function<bool(Amx, const HxRegisters &)>;

    /// Calls `hook` at every line this script runs (compiled with -d2/-d3) until removed;
    /// returning false stops the script. An exception in it is caught and logged, and the
    /// script goes on. Empty on a server without debug hooks.
    std::optional<DebugHook> add_debug_hook(HookFn hook) const {
        if (!HX_HAS(host(), add_debug_hook)) return std::nullopt;
        auto *user = new HookFn(std::move(hook));
        HxDebugHookFn trampoline = &Amx::hook_trampoline;
        if (!host()->add_debug_hook(raw_, trampoline, user)) {
            delete user;
            return std::nullopt;
        }
        return DebugHook{user, trampoline};
    }

    /// Removes the hook and frees it; false when the server no longer had it.
    bool remove_debug_hook(DebugHook hook) const {
        if (!HX_HAS(host(), remove_debug_hook)) return false;
        if (!host()->remove_debug_hook(raw_, hook.hook, hook.user)) return false;
        delete static_cast<HookFn *>(hook.user);
        return true;
    }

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
    static bool hook_trampoline(HxAmx *amx, const HxRegisters *at, void *user) noexcept;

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
    /// Asked before the scripts hear OnPlayerText, OnPlayerCommandText or OnDialogResponse;
    /// false stops it, as a filterscript run before every other would. Only those.
    virtual bool allow_event(std::string_view /* name */, const EventArgs &) { return true; }
};

/// How long a native may hold the script thread before it is reported as slow: while it
/// runs, every script and every player waits. Zero stops the reports. The default is 50 ms,
/// or HOXORION_PLUGIN_SLOW_NATIVE_MS (0 turns them off). A native is reported at most once a
/// minute.
namespace detail {
inline std::atomic<int64_t> &slow_native_us() {
    static std::atomic<int64_t> us{-1};
    return us;
}
} // namespace detail
inline void set_slow_native(std::chrono::microseconds limit) {
    detail::slow_native_us() = limit.count() < 0 ? 0 : limit.count();
}

namespace detail {
inline int64_t slow_native_limit() {
    int64_t us = slow_native_us().load();
    if (us >= 0) return us;
    us = 50000;
    if (const char *v = std::getenv("HOXORION_PLUGIN_SLOW_NATIVE_MS")) {
        char *end = nullptr;
        long long ms = std::strtoll(v, &end, 10);
        if (end != v && ms >= 0) us = ms * 1000;
    }
    slow_native_us() = us;
    return us;
}

/// Times a native until it goes out of scope, and reports it when it was slow, with where
/// the script called it (the first line names the native).
class Timed {
public:
    explicit Timed(HxAmx *raw) : raw_(raw), start_(std::chrono::steady_clock::now()) {}
    Timed(const Timed &) = delete;
    Timed &operator=(const Timed &) = delete;
    ~Timed() {
        try {
            int64_t limit = slow_native_limit();
            auto took = std::chrono::duration_cast<std::chrono::microseconds>(
                std::chrono::steady_clock::now() - start_);
            if (limit == 0 || took.count() < limit) return;
            auto at = Amx(raw_).caller();
            std::string key = at.empty() ? std::string("a native") : at[0];
            std::string text = "native held the script thread for " +
                               std::to_string(took.count() / 1000) +
                               " ms; slow work belongs on a thread of the plugin's own (Pool)";
            for (size_t i = 0; i < at.size(); ++i) text += (i == 0 ? " - " : ", ") + at[i];
            log::throttled(log::Level::Warn, key, std::chrono::minutes(1), text);
        } catch (...) {
        }
    }

private:
    HxAmx *raw_;
    std::chrono::steady_clock::time_point start_;
};
} // namespace detail

/// A native, as HX_NATIVE takes it.
using NativeImpl = HxCell (*)(Amx &, Args &);

/// The C function the server calls for native `F`: builds the arguments and catches anything
/// thrown, so the script sees a native that returned 0, not a dead server.
template <NativeImpl F> HxCell native_shim(HxAmx *raw, const HxCell *params) noexcept {
    detail::Timed timed(raw);
    try {
        Amx amx(raw);
        Args args(amx, params);
        return F(amx, args);
    } catch (...) {
        log::error_literal("a native threw; it returned 0");
        return 0;
    }
}

/// What a typed native throws to fail: the message is logged with where the script called the
/// native, and the script gets 0. Any other std::exception is reported the same way.
struct Error : std::runtime_error {
    using std::runtime_error::runtime_error;
};

namespace detail {
template <class T> using bare = std::remove_cv_t<std::remove_reference_t<T>>;

/// How a typed native reads an argument of type T, and its letter for HxNativeInfo.
template <class T, class = void> struct arg_of;
template <> struct arg_of<HxCell> {
    static constexpr char kind = 'i';
    static std::optional<HxCell> read(Args &a) { return a.next_int(); }
};
template <> struct arg_of<int32_t> {
    static constexpr char kind = 'i';
    static std::optional<int32_t> read(Args &a) {
        auto c = a.next_int();
        return c ? std::optional<int32_t>(static_cast<int32_t>(*c)) : std::nullopt;
    }
};
template <> struct arg_of<bool> {
    static constexpr char kind = 'b';
    static std::optional<bool> read(Args &a) { return a.next_bool(); }
};
template <> struct arg_of<double> {
    static constexpr char kind = 'f';
    static std::optional<double> read(Args &a) { return a.next_float(); }
};
template <> struct arg_of<float> {
    static constexpr char kind = 'f';
    static std::optional<float> read(Args &a) {
        auto v = a.next_float();
        return v ? std::optional<float>(static_cast<float>(*v)) : std::nullopt;
    }
};
template <> struct arg_of<std::string> {
    static constexpr char kind = 's';
    static std::optional<std::string> read(Args &a) { return a.next_string(); }
};
template <> struct arg_of<Buffer> {
    static constexpr char kind = 'B';
    static std::optional<Buffer> read(Args &a) { return a.next_buffer(); }
};
template <> struct arg_of<Array> {
    static constexpr char kind = 'a';
    static std::optional<Array> read(Args &a) { return a.next_array(); }
};
template <> struct arg_of<Ref> {
    static constexpr char kind = 'r';
    static std::optional<Ref> read(Args &a) { return a.next_ref(); }
};

/// A typed native's result as the cell the script gets: a float as a Float: of the script's
/// width, a bool as 1 or 0.
template <class R> HxCell to_cell(Amx &amx, R &&value) {
    using T = bare<R>;
    if constexpr (std::is_same_v<T, bool>) {
        return value ? 1 : 0;
    } else if constexpr (std::is_floating_point_v<T>) {
        return amx.float_cell(static_cast<double>(value));
    } else {
        static_assert(std::is_integral_v<T>, "a native returns an integer, a bool, a float or void");
        return static_cast<HxCell>(value);
    }
}

/// Logs `what` with where the script called the native, without letting anything escape.
inline void report(Amx &amx, const char *what) noexcept {
    try {
        std::string text = what;
        auto at = amx.caller();
        for (size_t i = 0; i < at.size(); ++i) text += (i == 0 ? " - " : ", ") + at[i];
        log::error(text);
    } catch (...) {
        log::error_literal("a native failed");
    }
}

template <class... A> struct letters {
    static constexpr char value[] = {arg_of<bare<A>>::kind..., '\0'};
};

template <class R, class Self, class... A> struct typed {
    template <R (*F)(A...)> static HxCell call(Amx &amx, Args &args) {
        // A braced list reads left to right: the arguments come in signature order.
        std::tuple<std::optional<bare<A>>...> read{arg_of<bare<A>>::read(args)...};
        size_t missing = 0;
        size_t position = 0;
        std::apply([&](auto &...v) { ((++position, missing = (!missing && !v) ? position : missing), ...); },
                   read);
        if (missing) {
            std::string what = "argument " + std::to_string(missing) + " is missing";
            report(amx, what.c_str());
            return 0;
        }
        return std::apply(
            [&](auto &...v) -> HxCell {
                if constexpr (std::is_void_v<R>) {
                    F(std::move(*v)...);
                    return 1;
                } else {
                    return to_cell(amx, F(std::move(*v)...));
                }
            },
            read);
    }
};
} // namespace detail

/// One native for HX_PLUGIN, as HX_NATIVE builds it.
struct NativeEntry {
    const char *name;
    HxNativeFn func;
    const char *args; ///< HxNativeInfo letters; nullptr for an `(Amx &, Args &)` native
    const char *doc = nullptr; ///< written above it in the include
};

/// A callback the plugin calls on the scripts, declared once: called on one script with
/// `cb(amx, a...)` or on every script with `cb.all(a...)`, each argument laid out by its type
/// (an integer, bool, float, std::string or std::vector<HxCell>), and described for the
/// include's `forward` by HX_CALLBACKS.
///
///     /// The slow work finished.
///     inline const hoxorion::Callback<int32_t, std::string> on_done{"OnHelloDone", "value,label",
///                                                                    "The slow work finished."};
///     on_done(amx, 42, "done");
///     HX_CALLBACKS(on_done)
template <class... A> class Callback {
public:
    constexpr Callback(const char *name, const char *params = nullptr, const char *doc = nullptr)
        : name_(name), params_(params), doc_(doc) {}

    CallResult operator()(const Amx &amx, const A &...a) const {
        return amx.call_public(name_, {value_of(a)...});
    }

    /// On every script reachable now.
    void all(const A &...a) const {
        each_script([&](Amx &amx) { (*this)(amx, a...); });
    }

    HxNativeInfo info() const { return HxNativeInfo{name_, letters_, params_, doc_}; }

private:
    template <class T> static HxValue value_of(const T &v) {
        if constexpr (std::is_same_v<T, std::string>) return hx_string(v.c_str());
        else if constexpr (std::is_same_v<T, std::vector<HxCell>>)
            return hx_array(v.data(), static_cast<uint32_t>(v.size()));
        else if constexpr (std::is_floating_point_v<T>) return hx_float(static_cast<double>(v));
        else {
            static_assert(std::is_integral_v<T>, "a callback argument is an integer, bool, float, "
                                                 "std::string or std::vector<HxCell>");
            return hx_cell(static_cast<HxCell>(v));
        }
    }
    template <class T> static constexpr char letter() {
        if constexpr (std::is_same_v<T, std::string>) return 's';
        else if constexpr (std::is_same_v<T, std::vector<HxCell>>) return 'a';
        else if constexpr (std::is_same_v<T, bool>) return 'b';
        else if constexpr (std::is_floating_point_v<T>) return 'f';
        else return 'i';
    }
    static constexpr char letters_[] = {letter<A>()..., '\0'};

    const char *name_;
    const char *params_;
    const char *doc_;
};

namespace detail {
template <class... C> std::array<HxNativeInfo, sizeof...(C)> infos(const C &...c) {
    return {c.info()...};
}
inline NativeEntry documented(NativeEntry e, const char *doc) {
    e.doc = doc;
    return e;
}
} // namespace detail

namespace detail {
template <class Fn> struct native_of;

/// `HxCell f(Amx &, Args &)`: reads its own arguments.
template <> struct native_of<HxCell (*)(Amx &, Args &)> {
    template <HxCell (*F)(Amx &, Args &)> static NativeEntry make(const char *name) {
        return NativeEntry{name, &native_shim<F>, nullptr};
    }
};

template <class F> HxCell run_typed(HxAmx *raw, const HxCell *params, F &&body) noexcept {
    Timed timed(raw);
    Amx amx(raw);
    try {
        Args args(amx, params);
        return body(amx, args);
    } catch (const std::exception &e) {
        report(amx, e.what());
    } catch (...) {
        report(amx, "a native threw");
    }
    return 0;
}

/// `R f(Amx &, A...)`: the script, then typed arguments.
template <class R, class... A> struct native_of<R (*)(Amx &, A...)> {
    template <R (*F)(Amx &, A...)> static HxCell shim(HxAmx *raw, const HxCell *params) noexcept {
        return run_typed(raw, params, [](Amx &amx, Args &args) -> HxCell {
            std::tuple<std::optional<bare<A>>...> read{arg_of<bare<A>>::read(args)...};
            size_t missing = 0, position = 0;
            std::apply([&](auto &...v) { ((++position, missing = (!missing && !v) ? position : missing), ...); }, read);
            if (missing) {
                report(amx, ("argument " + std::to_string(missing) + " is missing").c_str());
                return 0;
            }
            return std::apply(
                [&](auto &...v) -> HxCell {
                    if constexpr (std::is_void_v<R>) {
                        F(amx, std::move(*v)...);
                        return 1;
                    } else {
                        return to_cell(amx, F(amx, std::move(*v)...));
                    }
                },
                read);
        });
    }
    template <R (*F)(Amx &, A...)> static NativeEntry make(const char *name) {
        return NativeEntry{name, &shim<F>, letters<A...>::value};
    }
};

/// `R f(A...)`: typed arguments only.
template <class R, class... A> struct native_of<R (*)(A...)> {
    template <R (*F)(A...)> static HxCell shim(HxAmx *raw, const HxCell *params) noexcept {
        return run_typed(raw, params, [](Amx &amx, Args &args) -> HxCell {
            return typed<R, void, A...>::template call<F>(amx, args);
        });
    }
    template <R (*F)(A...)> static NativeEntry make(const char *name) {
        return NativeEntry{name, &shim<F>, letters<A...>::value};
    }
};
} // namespace detail

/// Runs `f`, swallowing anything it throws — every exported function goes through this.
/// `what` is logged as given, a literal, so reporting the exception allocates nothing.
template <class F> void guard(const char *what, F &&f) noexcept {
    try {
        f();
    } catch (...) {
        log::error_literal(what);
    }
}

inline bool Amx::hook_trampoline(HxAmx *amx, const HxRegisters *at, void *user) noexcept {
    if (!at || !user) return true;
    try {
        return (*static_cast<HookFn *>(user))(Amx(amx), *at);
    } catch (const std::exception &e) {
        log::error(std::string("a debug hook threw: ") + e.what());
    } catch (...) {
        log::error("a debug hook threw");
    }
    return true;
}

} // namespace hoxorion

/// One native for HX_PLUGIN: its script name and the function — `HxCell f(Amx &, Args &)`
/// reading its own arguments, or a typed one, `R f([Amx &,] A...)`, whose arguments (HxCell,
/// int32_t, bool, float, double, std::string, Buffer, Array, Ref) and result (an integer, a
/// bool, a float or void) are read off the signature.
#define HX_NATIVE(name, fn)                                                                    \
    ::hoxorion::detail::native_of<decltype(&fn)>::template make<&fn>(name)

/// HX_NATIVE with its documentation, written above it in the include.
#define HX_NATIVE_DOC(name, fn, doc) ::hoxorion::detail::documented(HX_NATIVE(name, fn), doc)

/// Describes the callbacks (hoxorion::Callback) the plugin calls, for the include's `forward`s.
#define HX_CALLBACKS(...)                                                                      \
    extern "C" HX_EXPORT const HxNativeInfo *hoxorion_plugin_callbacks(uint32_t *count) {      \
        static const auto info = ::hoxorion::detail::infos(__VA_ARGS__);                       \
        if (count) *count = static_cast<uint32_t>(info.size());                                \
        return info.data();                                                                    \
    }

/// Generates the exports for plugin class `Type` and registers the natives that follow it.
/// A plugin with no natives uses HX_PLUGIN_WITHOUT_NATIVES(Type) instead.
#define HX_PLUGIN(Type, ...)                                                                   \
    static const ::hoxorion::NativeEntry hx_natives[] = {{nullptr, nullptr, nullptr, nullptr}, __VA_ARGS__}; \
    HX_PLUGIN_EXPORTS(Type)

/// HX_PLUGIN for a plugin that only listens (tick, players, posted work) and adds no native.
#define HX_PLUGIN_WITHOUT_NATIVES(Type)                                                        \
    static const ::hoxorion::NativeEntry hx_natives[] = {{nullptr, nullptr, nullptr, nullptr}};        \
    HX_PLUGIN_EXPORTS(Type)

/// The exports themselves. Every one runs inside `guard`, so nothing thrown leaves it; the
/// first entry of `hx_natives` is an empty one, which is what lets the list be empty.
#define HX_PLUGIN_EXPORTS(Type)                                                                \
    static Type *hx_instance = nullptr;                                                        \
    extern "C" HX_EXPORT uint32_t hoxorion_plugin_abi_version(void) { return HX_ABI_VERSION; } \
    extern "C" HX_EXPORT bool hoxorion_plugin_load(const HxHostApi *h) {                       \
        if (!h || h->size < HX_HOST_API_BASE_SIZE) return false;                               \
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
    extern "C" HX_EXPORT const HxNativeInfo *hoxorion_plugin_natives(uint32_t *count) {        \
        static HxNativeInfo info[sizeof hx_natives / sizeof hx_natives[0]];                    \
        uint32_t n = 0;                                                                        \
        for (const auto &e : hx_natives)                                                       \
            if (e.name) info[n++] = HxNativeInfo{e.name, e.args, nullptr, e.doc};                              \
        if (count) *count = n;                                                                 \
        return info;                                                                           \
    }                                                                                          \
    extern "C" HX_EXPORT bool hoxorion_plugin_filter(const char *name, const HxValue *args,    \
                                                     uint32_t count) {                         \
        bool allowed = true;                                                                   \
        ::hoxorion::guard("a plugin threw filtering an event", [&] {                           \
            if (hx_instance && name)                                                           \
                allowed = hx_instance->allow_event(name, ::hoxorion::EventArgs(args, count));  \
        });                                                                                    \
        return allowed;                                                                        \
    }                                                                                          \
    extern "C" HX_EXPORT void hoxorion_plugin_event(const char *name, const HxValue *args,    \
                                                    uint32_t count) {                          \
        ::hoxorion::guard("a plugin threw hearing an event", [&] {                             \
            if (hx_instance && name)                                                           \
                hx_instance->on_event(name, ::hoxorion::EventArgs(args, count));               \
        });                                                                                    \
    }

#endif // HOXORION_PLUGIN_HPP
