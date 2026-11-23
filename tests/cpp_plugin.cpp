// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors
//
// The plugin tests/host.c drives, written against plugin.hpp: the same natives as
// tests/c_plugin.c, plus two that throw, to prove nothing thrown leaves the plugin.

#include <hoxorion/plugin.hpp>

#include <mutex>
#include <stdexcept>
#include <thread>

namespace {

HxCell events = 0;
HxCell players = 0;

// Threads started by Test_Post, joined on unload so none outlives the plugin.
std::mutex threads_lock;
std::vector<std::thread> threads;

void done(HxCell value) {
    hoxorion::with_script(0, [value](hoxorion::Amx &amx) { amx.call_public("OnDone", {hx_cell(value)}); });
}

struct TestPlugin : hoxorion::Plugin {
    void on_load() override { hoxorion::log::info("c++ test plugin loaded"); }
    void on_unload() override {
        std::lock_guard<std::mutex> lock(threads_lock);
        for (auto &t : threads) t.join();
        threads.clear();
    }
    void on_player_connect(int32_t player) override { players = player * 10; }
    void on_player_disconnect(int32_t player, int32_t reason) override {
        if (players == player * 10) players += reason;
    }
    void on_event(std::string_view, const hoxorion::EventArgs &args) override {
        events += 1000;
        for (size_t i = 0; i < args.size(); ++i) {
            if (auto n = args.integer(i)) events += *n;
            if (auto t = args.text(i)) events += static_cast<HxCell>(t->size());
        }
    }
};

HxCell greet(hoxorion::Amx &, hoxorion::Args &args) {
    auto name = args.next_string();
    auto out = args.next_buffer();
    if (!name || !out || !out->write("Hello, " + *name + "!")) return 0;
    return static_cast<HxCell>(name->size());
}

HxCell sum(hoxorion::Amx &, hoxorion::Args &args) {
    auto array = args.next_array();
    if (!array) return 0;
    auto values = array->get();
    if (!values) return 0;
    HxCell total = 0;
    for (auto &v : *values) {
        total += v;
        v *= 2;
    }
    return array->set(*values) ? total : 0;
}

HxCell double_it(hoxorion::Amx &, hoxorion::Args &args) {
    auto ref = args.next_ref();
    auto value = ref ? ref->get() : std::nullopt;
    return value && ref->set(*value * 2);
}

HxCell half(hoxorion::Amx &, hoxorion::Args &args) {
    auto ref = args.next_ref();
    auto value = ref ? ref->get_float() : std::nullopt;
    return value && ref->set_float(*value / 2);
}

HxCell call_host(hoxorion::Amx &amx, hoxorion::Args &args) {
    auto a = args.next_int();
    auto b = args.next_int();
    if (!a || !b) return 0;
    HxCell product = 0;
    char word[8] = {};
    auto r = amx.call_native("Host_Add", {hx_cell(*a), hx_cell(*b), hx_out_cell(&product),
                                          hx_out_string(word, sizeof word)});
    if (!r.done() || amx.call_native("Missing").status != HX_CALL_MISSING) return 0;
    return std::string(word) == "sum" ? r.value + product : 0;
}

HxCell events_seen(hoxorion::Amx &, hoxorion::Args &) { return events; }
HxCell players_seen(hoxorion::Amx &, hoxorion::Args &) { return players; }

HxCell post_three(hoxorion::Amx &, hoxorion::Args &args) {
    auto value = args.next_int();
    if (!value) return 0;
    HxCell v = *value;
    {
        std::lock_guard<std::mutex> lock(threads_lock);
        threads.emplace_back([v] { hoxorion::post([v] { done(v * 5); }); });
    }
    hoxorion::post([v] { done(v * 2); });
    hoxorion::post_after(20, [v] { done(v * 3); });
    return 1;
}

HxCell throws(hoxorion::Amx &, hoxorion::Args &) { throw std::runtime_error("from a native"); }

HxCell post_throw(hoxorion::Amx &, hoxorion::Args &) {
    return hoxorion::post([] {
        done(0);
        throw std::runtime_error("from a task");
    });
}

} // namespace

HX_PLUGIN(TestPlugin,
    HX_NATIVE("Test_Greet", greet),
    HX_NATIVE("Test_Sum", sum),
    HX_NATIVE("Test_Double", double_it),
    HX_NATIVE("Test_Half", half),
    HX_NATIVE("Test_CallHost", call_host),
    HX_NATIVE("Test_Events", events_seen),
    HX_NATIVE("Test_Players", players_seen),
    HX_NATIVE("Test_Post", post_three),
    HX_NATIVE("Test_Throw", throws),
    HX_NATIVE("Test_PostThrow", post_throw))
