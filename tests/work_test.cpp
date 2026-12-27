// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors
//
// work.hpp and the slow-native and throttled-log parts of plugin.hpp, against a smallest
// server (fake_host.h), under the sanitizers.

#include <hoxorion/work.hpp>

#include "fake_host.h"

using namespace std::chrono_literals;

static HxHostApi table;

static int reply_test() {
    auto reply = hoxorion::Reply::to(hoxorion::Amx(fake_script), "OnDone");
    CHECK(reply.has_value());
    std::thread([r = *reply] { r.send({7, "rows", std::vector<HxCell>{1, 2}, 1.5}); }).join();
    CHECK(fake_call_count == 0);
    CHECK(fake_tick() == 1);
    CHECK(std::string(fake_calls[0]) == "OnDone i:7 s:rows a:1,2 f:1.5");
    return 0;
}

static int pool_test() {
    std::vector<int> seen;
    std::mutex lock;
    std::atomic<int> counted{0};
    {
        hoxorion::Pool pool("t", 4, 256);
        for (int i = 0; i < 200; ++i)
            CHECK(pool.run_keyed(std::string("player-7"), [&, i] {
                std::lock_guard<std::mutex> g(lock);
                seen.push_back(i);
            }) == hoxorion::Pool::Taken);
        for (int i = 0; i < 100; ++i)
            while (pool.run([&] { ++counted; }) != hoxorion::Pool::Taken) std::this_thread::yield();
        CHECK(pool.run([] { throw std::runtime_error("boom"); }) == hoxorion::Pool::Taken);
    }
    CHECK(seen.size() == 200);
    for (int i = 0; i < 200; ++i) CHECK(seen[static_cast<size_t>(i)] == i);
    CHECK(counted == 100);
    CHECK(fake_logged("a job of a Pool threw") == 1);

    int result = 0;
    {
        hoxorion::Pool pool("t", 1, 4);
        CHECK(pool.run_then([] { return 41 + 1; }, [&](int v) { result = v; }) == hoxorion::Pool::Taken);
    }
    CHECK(result == 0);
    fake_run_all();
    CHECK(result == 42);
    return 0;
}

static int timer_test() {
    int ticks = 0, once = 0;
    auto t = hoxorion::timer::every(1ms, [&] { ++ticks; });
    CHECK(t.has_value());
    for (int i = 0; i < 3; ++i) {
        fake_sleep_ms(2);
        fake_tick();
    }
    CHECK(ticks == 3);
    t->cancel();
    fake_sleep_ms(2);
    fake_tick();
    CHECK(ticks == 3 && fake_task_count == 0);
    auto never = hoxorion::timer::after(0ms, [&] { once = 1000; });
    never->cancel();
    hoxorion::timer::after(0ms, [&] { ++once; });
    fake_run_all();
    CHECK(once == 1);
    return 0;
}

static int handles_test() {
    hoxorion::HandleMap<std::string> m;
    CHECK(m.insert("a") == 1 && m.insert("b") == 2);
    CHECK(m.remove(1) == std::optional<std::string>("a"));
    CHECK(m.get(1) == nullptr && m.insert("c") == 3);
    CHECK(*m.get(2) == "b" && m.size() == 2);
    return 0;
}

static int log_test() {
    for (int i = 0; i < 5; ++i) hoxorion::log::throttled(hoxorion::log::Level::Warn, "db", 40ms, "db unreachable");
    CHECK(fake_logged("db unreachable") == 1);
    fake_sleep_ms(45);
    hoxorion::log::throttled(hoxorion::log::Level::Warn, "db", 40ms, "db unreachable");
    CHECK(fake_logged("db unreachable (4 more like it held back)") == 1);

    hoxorion::set_slow_native(5ms);
    { hoxorion::detail::Timed fast(fake_script); }
    CHECK(!fake_logged("native held the script thread"));
    {
        hoxorion::detail::Timed slow(fake_script);
        fake_sleep_ms(10);
    }
    CHECK(fake_logged("native held the script thread for") == 1);
    CHECK(fake_logged("Slow_Native, run (work.pwn:3)") == 1);
    return 0;
}

static int config_test() {
    auto parsed = hoxorion::Config::parse("# settings\n"
                                          "HOX_CPP_HOST = db.local   # where\n"
                                          "export HOX_CPP_PORT=3306\n"
                                          "HOX_CPP_GREETING=\"two  spaces\\n\\\"quoted\\\"\"\n"
                                          "HOX_CPP_RAW='a \\n stays'\n"
                                          "HOX_CPP_COLOR=#fff\n");
    CHECK(std::holds_alternative<hoxorion::Config>(parsed));
    auto &c = std::get<hoxorion::Config>(parsed);
    CHECK(c.get("HOX_CPP_HOST") == std::optional<std::string>("db.local"));
    CHECK(c.get_int("HOX_CPP_PORT") == std::optional<int64_t>(3306));
    CHECK(c.get("HOX_CPP_GREETING") == std::optional<std::string>("two  spaces\n\"quoted\""));
    CHECK(c.get("HOX_CPP_RAW") == std::optional<std::string>("a \\n stays"));
    CHECK(c.get("HOX_CPP_COLOR") == std::optional<std::string>("#fff"));
    CHECK(c.get_or("HOX_CPP_MISSING", "x") == "x");
    const char *wrong[] = {"A=1\nno equals", "1KEY=1", "A=\"open", "A=\"x\" y"};
    const size_t lines[] = {2, 1, 1, 1};
    for (int i = 0; i < 4; ++i) {
        auto r = hoxorion::Config::parse(wrong[i]);
        CHECK(std::holds_alternative<hoxorion::Config::Error>(r));
        CHECK(std::get<hoxorion::Config::Error>(r).line == lines[i]);
    }
    return 0;
}

int main() {
    table = fake_host_table();
    hoxorion::host() = &table;
    int failed = reply_test() || pool_test() || timer_test() || handles_test() || log_test() || config_test();
    if (!failed) std::puts("work.hpp: every check passed");
    return failed;
}
