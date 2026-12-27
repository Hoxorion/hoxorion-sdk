// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors
//
// Work off the script thread, and what comes with it (C++17, header-only), as the Rust SDK's
// `work`, `timer`, `handles` and `config` modules and its `Reply`:
//
//   Reply       a public of the script that called a native, called later from any thread
//   Pool        threads of the plugin's own, bounded, with keyed lanes that keep order
//   timer       once after a delay or again and again, on the script thread, cancellable
//   HandleMap   numbers a script keeps for values the plugin holds
//   Config      settings from a .env file, the environment winning over it
//
//     static hoxorion::Pool pool("mysql", 4, 256);
//
//     static bool query(hoxorion::Amx &amx, const std::string &sql) {
//         auto reply = hoxorion::Reply::to(amx, "OnQueryDone");
//         if (!reply) return false;
//         return pool.run([reply = *reply, sql]() mutable {
//             reply.send({hoxorion::Arg(run_query(sql))});
//         }) == hoxorion::Pool::Taken;
//     }

#ifndef HOXORION_WORK_HPP
#define HOXORION_WORK_HPP

#include <hoxorion/plugin.hpp>

#include <condition_variable>
#include <deque>
#include <limits>
#include <map>
#include <thread>
#include <variant>

namespace hoxorion {

// ── Reply ───────────────────────────────────────────────────────────────────

/// One argument a Reply carries: owned, so it can cross to another thread and back.
class Arg {
public:
    Arg(HxCell v) : v_(v) {}
    Arg(int32_t v) : v_(static_cast<HxCell>(v)) {}
    Arg(bool v) : v_(static_cast<HxCell>(v ? 1 : 0)) {}
    Arg(double v) : v_(v) {}
    Arg(float v) : v_(static_cast<double>(v)) {}
    Arg(std::string v) : v_(std::move(v)) {}
    Arg(const char *v) : v_(std::string(v)) {}
    Arg(std::vector<HxCell> v) : v_(std::move(v)) {}

    /// The value as call_public takes it, pointing into this Arg.
    HxValue value() const {
        HxValue out{};
        if (auto *c = std::get_if<HxCell>(&v_)) {
            out.kind = HX_VALUE_CELL;
            out.cell = *c;
        } else if (auto *d = std::get_if<double>(&v_)) {
            out.kind = HX_VALUE_FLOAT;
            out.real = *d;
        } else if (auto *s = std::get_if<std::string>(&v_)) {
            out.kind = HX_VALUE_STRING;
            out.len = static_cast<uint32_t>(s->size());
            out.data = const_cast<char *>(s->data());
        } else if (auto *a = std::get_if<std::vector<HxCell>>(&v_)) {
            out.kind = HX_VALUE_ARRAY;
            out.len = static_cast<uint32_t>(a->size());
            out.data = const_cast<HxCell *>(a->data());
        }
        return out;
    }

private:
    std::variant<HxCell, double, std::string, std::vector<HxCell>> v_;
};

/// The script that called a native, and a public of it to call later from any thread: the
/// answer to work a native started and a thread of the plugin finishes. The public runs on
/// the script thread at the next tick; a script that unloaded meanwhile is not called.
class Reply {
public:
    /// A reply to `amx`'s public `name`; empty when the script cannot be named (a handle
    /// past its call).
    static std::optional<Reply> to(const Amx &amx, std::string name) {
        auto id = amx.id();
        if (!id) return std::nullopt;
        return Reply(*id, std::move(name));
    }

    int32_t script() const { return script_; }
    const std::string &name() const { return name_; }

    /// Calls the public with `args` at the next tick. Any thread. False if the server takes
    /// no tasks (shutting down); nothing is called then.
    bool send(std::vector<Arg> args) const {
        return post([script = script_, name = name_, args = std::move(args)] {
            bool reached = with_script(script, [&](Amx &amx) {
                std::vector<HxValue> values;
                values.reserve(args.size());
                for (const Arg &a : args) values.push_back(a.value());
                if (amx.call_public(name.c_str(), std::move(values)).status == HX_CALL_FAILED)
                    log::warn("the reply to " + name + " could not be called");
            });
            if (!reached) log::debug("the reply to " + name + " found its script gone");
        });
    }

    /// Runs `f(Amx &)` with the script at the next tick, for a reply that does more than one
    /// call. False if the server takes no tasks.
    template <class F> bool send_with(F f) const {
        return post([script = script_, f = std::move(f)]() mutable { with_script(script, f); });
    }

private:
    Reply(int32_t script, std::string name) : script_(script), name_(std::move(name)) {}
    int32_t script_;
    std::string name_;
};

// ── Pool ────────────────────────────────────────────────────────────────────

/// A fixed set of threads with a bounded queue each, for work too slow for the script thread.
/// Jobs given the same key run on the same thread, one after another, in the order given.
/// Destroying the pool runs the jobs already queued, then ends its threads. A job that throws
/// is logged and the thread goes on with the next.
class Pool {
public:
    /// What run() and run_keyed() answer.
    enum Outcome { Taken, Full, Stopped };

    /// `threads` threads, each holding at most `capacity` jobs waiting; both at least 1.
    Pool(const std::string &name, size_t threads, size_t capacity)
        : name_(name), capacity_(capacity ? capacity : 1), lanes_(threads ? threads : 1) {
        for (auto &lane : lanes_) lane.thread = std::thread([&lane] { work(lane); });
    }
    Pool(const Pool &) = delete;
    Pool &operator=(const Pool &) = delete;
    ~Pool() {
        for (auto &lane : lanes_) {
            std::lock_guard<std::mutex> g(lane.lock);
            lane.stopping = true;
            lane.ready.notify_one();
        }
        for (auto &lane : lanes_)
            if (lane.thread.joinable()) lane.thread.join();
    }

    size_t threads() const { return lanes_.size(); }

    /// Runs `job` on the first thread with room. Not run unless Taken.
    Outcome run(std::function<void()> job) {
        size_t start = next_.fetch_add(1);
        bool full = false;
        for (size_t i = 0; i < lanes_.size(); ++i) {
            Outcome o = give(lanes_[(start + i) % lanes_.size()], job);
            if (o == Taken) return Taken;
            full |= o == Full;
        }
        return full ? Full : Stopped;
    }

    /// Runs `job` on the thread `key` maps to: same key, same thread, in order. Full when that
    /// thread holds `capacity` jobs (the job does not move to another, which would break the
    /// order).
    template <class K> Outcome run_keyed(const K &key, std::function<void()> job) {
        return give(lanes_[std::hash<K>{}(key) % lanes_.size()], job);
    }

    /// Runs `job` here, then `done(result)` on the script thread at the next tick.
    template <class J, class D> Outcome run_then(J job, D done) {
        return run([job = std::move(job), done = std::move(done)]() mutable {
            post([value = job(), done = std::move(done)]() mutable { done(std::move(value)); });
        });
    }

private:
    struct Lane {
        std::mutex lock;
        std::condition_variable ready;
        std::deque<std::function<void()>> jobs;
        bool stopping = false;
        std::thread thread;
    };

    Outcome give(Lane &lane, std::function<void()> &job) {
        std::lock_guard<std::mutex> g(lane.lock);
        if (lane.stopping) return Stopped;
        if (lane.jobs.size() >= capacity_) return Full;
        lane.jobs.push_back(std::move(job));
        lane.ready.notify_one();
        return Taken;
    }

    static void work(Lane &lane) {
        for (;;) {
            std::function<void()> job;
            {
                std::unique_lock<std::mutex> g(lane.lock);
                lane.ready.wait(g, [&] { return lane.stopping || !lane.jobs.empty(); });
                if (lane.jobs.empty()) return;
                job = std::move(lane.jobs.front());
                lane.jobs.pop_front();
            }
            try {
                job();
            } catch (...) {
                log::error_literal("a job of a Pool threw");
            }
        }
    }

    std::string name_;
    size_t capacity_;
    std::atomic<size_t> next_{0};
    std::deque<Lane> lanes_;
};

// ── Timers ──────────────────────────────────────────────────────────────────

/// A timer started by timer::after() or timer::every(). Copies share the timer. Destroying it
/// does not cancel it: only cancel() stops it. A timer still waiting when the server stops
/// runs once then, as every task does, and not again.
class Timer {
public:
    Timer() : cancelled_(std::make_shared<std::atomic<bool>>(true)) {}
    explicit Timer(std::shared_ptr<std::atomic<bool>> c) : cancelled_(std::move(c)) {}
    /// It does not run again, nor at all if it has not run yet. Any thread.
    void cancel() const { *cancelled_ = true; }
    bool cancelled() const { return *cancelled_; }

private:
    std::shared_ptr<std::atomic<bool>> cancelled_;
};

namespace timer {
namespace detail {
inline uint32_t ms(std::chrono::milliseconds d) {
    auto c = d.count();
    if (c < 1) return 1;
    return c > std::numeric_limits<uint32_t>::max() ? std::numeric_limits<uint32_t>::max()
                                                    : static_cast<uint32_t>(c);
}
inline bool schedule(uint32_t interval, std::shared_ptr<std::atomic<bool>> flag,
                     std::shared_ptr<std::function<void()>> f) {
    bool posted = post_after(interval, [interval, flag, f] {
        if (*flag) return;
        (*f)();
        if (!*flag && !schedule(interval, flag, f)) *flag = true;
    });
    if (!posted) *flag = true;
    return posted;
}
} // namespace detail

/// Runs `f` once, `delay` from now, on the script thread. Empty if the server takes no tasks.
inline std::optional<Timer> after(std::chrono::milliseconds delay, std::function<void()> f) {
    auto flag = std::make_shared<std::atomic<bool>>(false);
    bool posted = post_after(delay.count() <= 0 ? 0 : detail::ms(delay), [flag, f = std::move(f)] {
        if (!flag->exchange(true)) f();
    });
    if (!posted) return std::nullopt;
    return Timer(flag);
}

/// Runs `f` every `interval` (at least a millisecond), the first time `interval` from now,
/// until cancelled. The next run counts from the end of the one before. Empty if the server
/// takes no tasks.
inline std::optional<Timer> every(std::chrono::milliseconds interval, std::function<void()> f) {
    auto flag = std::make_shared<std::atomic<bool>>(false);
    if (!detail::schedule(detail::ms(interval), flag,
                          std::make_shared<std::function<void()>>(std::move(f))))
        return std::nullopt;
    return Timer(flag);
}
} // namespace timer

// ── Handles ─────────────────────────────────────────────────────────────────

/// Values by handle, a number a script keeps. Handles start at 1 (0 is "none"), fit a 32-bit
/// cell, and a removed one is not given again until every other number has been.
template <class T> class HandleMap {
public:
    /// Keeps `value`; its handle, or 0 when every handle is in use.
    HxCell insert(T value) {
        constexpr HxCell last = std::numeric_limits<int32_t>::max();
        if (values_.size() >= static_cast<size_t>(last)) return 0;
        while (values_.count(next_)) next_ = next_ >= last ? 1 : next_ + 1;
        HxCell handle = next_;
        next_ = handle >= last ? 1 : handle + 1;
        values_.emplace(handle, std::move(value));
        return handle;
    }
    T *get(HxCell handle) {
        auto it = values_.find(handle);
        return it == values_.end() ? nullptr : &it->second;
    }
    const T *get(HxCell handle) const {
        auto it = values_.find(handle);
        return it == values_.end() ? nullptr : &it->second;
    }
    /// Takes the value out; the handle means nothing after.
    std::optional<T> remove(HxCell handle) {
        auto it = values_.find(handle);
        if (it == values_.end()) return std::nullopt;
        std::optional<T> out(std::move(it->second));
        values_.erase(it);
        return out;
    }
    bool contains(HxCell handle) const { return values_.count(handle) != 0; }
    size_t size() const { return values_.size(); }
    bool empty() const { return values_.empty(); }
    void clear() { values_.clear(); }
    auto begin() { return values_.begin(); }
    auto end() { return values_.end(); }

private:
    std::unordered_map<HxCell, T> values_;
    HxCell next_ = 1;
};

// ── Config ──────────────────────────────────────────────────────────────────

/// Settings from a .env file: `KEY=value` a line, `#` comments, `export` read as nothing,
/// double quotes with `\n \t \" \\`, single quotes taken as written. A variable of the same
/// name in the environment wins over the file.
class Config {
public:
    /// What went wrong: the line (from 1, 0 for a file that cannot be read) and why.
    struct Error {
        size_t line;
        std::string reason;
    };

    /// Settings from `text`, a .env file's contents; the first wrong line otherwise.
    static std::variant<Config, Error> parse(std::string_view text) {
        Config config;
        size_t n = 0;
        while (!text.empty()) {
            ++n;
            size_t end = text.find('\n');
            std::string_view line = trim(text.substr(0, end));
            text = end == std::string_view::npos ? std::string_view() : text.substr(end + 1);
            if (line.empty() || line[0] == '#') continue;
            if (line.substr(0, 7) == "export ") line = trim(line.substr(7));
            size_t eq = line.find('=');
            if (eq == std::string_view::npos) return Error{n, "no `=`"};
            std::string_view key = trim(line.substr(0, eq));
            if (!valid_key(key)) return Error{n, "a key is letters, digits, `_` and `.`"};
            std::string value;
            if (const char *why = read_value(trim(line.substr(eq + 1)), value)) return Error{n, why};
            config.values_[std::string(key)] = std::move(value);
        }
        return config;
    }

    /// Reads `path`.
    static std::variant<Config, Error> load(const std::string &path) {
        std::ifstream in(path, std::ios::binary);
        if (!in) return Error{0, "cannot read " + path};
        std::string text((std::istreambuf_iterator<char>(in)), std::istreambuf_iterator<char>());
        return parse(text);
    }

    /// The setting `key`: the environment's, or else the file's.
    std::optional<std::string> get(const std::string &key) const {
        if (const char *env = std::getenv(key.c_str())) return std::string(env);
        auto it = values_.find(key);
        return it == values_.end() ? std::nullopt : std::optional<std::string>(it->second);
    }
    std::string get_or(const std::string &key, const std::string &fallback) const {
        auto v = get(key);
        return v ? *v : fallback;
    }
    /// The setting as an integer; empty when not set or not a whole number.
    std::optional<int64_t> get_int(const std::string &key) const {
        auto v = get(key);
        if (!v || v->empty()) return std::nullopt;
        char *end = nullptr;
        long long n = std::strtoll(v->c_str(), &end, 10);
        return *end == '\0' ? std::optional<int64_t>(n) : std::nullopt;
    }

private:
    static std::string_view trim(std::string_view t) {
        while (!t.empty() && (t.front() == ' ' || t.front() == '\t' || t.front() == '\r'))
            t.remove_prefix(1);
        while (!t.empty() && (t.back() == ' ' || t.back() == '\t' || t.back() == '\r'))
            t.remove_suffix(1);
        return t;
    }
    static bool valid_key(std::string_view k) {
        if (k.empty() || !(std::isalpha(static_cast<unsigned char>(k[0])) || k[0] == '_'))
            return false;
        for (char c : k)
            if (!(std::isalnum(static_cast<unsigned char>(c)) || c == '_' || c == '.')) return false;
        return true;
    }
    static bool rest_is_comment(std::string_view after) {
        after = trim(after);
        return after.empty() || after[0] == '#';
    }
    /// Fills `out`; the reason when the value is not well formed.
    static const char *read_value(std::string_view rest, std::string &out) {
        if (!rest.empty() && rest[0] == '"') {
            for (size_t i = 1; i < rest.size(); ++i) {
                char c = rest[i];
                if (c == '"') return rest_is_comment(rest.substr(i + 1)) ? nullptr : "text after the closing quote";
                if (c == '\\') {
                    if (++i == rest.size()) return "a `\\` at the end";
                    char e = rest[i];
                    out += e == 'n' ? '\n' : e == 't' ? '\t' : e == 'r' ? '\r' : e;
                } else {
                    out += c;
                }
            }
            return "an unclosed `\"`";
        }
        if (!rest.empty() && rest[0] == '\'') {
            size_t close = rest.find('\'', 1);
            if (close == std::string_view::npos) return "an unclosed `'`";
            if (!rest_is_comment(rest.substr(close + 1))) return "text after the closing quote";
            out.assign(rest.substr(1, close - 1));
            return nullptr;
        }
        size_t hash = rest.find(" #");
        out.assign(trim(rest.substr(0, hash)));
        return nullptr;
    }

    std::map<std::string, std::string> values_;
};

} // namespace hoxorion

#endif // HOXORION_WORK_HPP
