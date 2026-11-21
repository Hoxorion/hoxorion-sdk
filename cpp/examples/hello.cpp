// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors
//
// An example plugin in C++.
#include <hoxorion/plugin.hpp>

#include <thread>

struct Hello : hoxorion::Plugin {
    void on_load() override { hoxorion::log::info("hello loaded"); }
    void on_player_connect(int32_t player) override {
        hoxorion::log::info("player " + std::to_string(player) + " joined");
    }
};

// native Hello_Greet(const name[], out[], size = sizeof(out));
static HxCell greet(hoxorion::Amx &, hoxorion::Args &args) {
    auto name = args.next_string();
    auto out = args.next_buffer();
    if (!name || !out) return 0;
    out->write("Hello, " + *name + "!");
    return static_cast<HxCell>(name->size());
}

// native Hello_Slow(value); — doubles it on a thread, then calls OnHelloDone(value).
static HxCell slow(hoxorion::Amx &amx, hoxorion::Args &args) {
    auto value = args.next_int();
    auto script = amx.id();
    if (!value || !script) return 0;
    std::thread([value = *value, script = *script] {
        HxCell result = value * 2; // the slow part
        hoxorion::post([result, script] {
            hoxorion::with_script(script, [result](hoxorion::Amx &amx) {
                amx.call_public("OnHelloDone", {hx_cell(result)});
            });
        });
    }).detach();
    return 1;
}

HX_PLUGIN(Hello,
    HX_NATIVE("Hello_Greet", greet),
    HX_NATIVE("Hello_Slow", slow))
