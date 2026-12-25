// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors
//
// An example plugin in C++.
#include <hoxorion/plugin.hpp>

#include <string>
#include <thread>

struct Hello : hoxorion::Plugin {
    void on_load() override {
        hoxorion::log::apply_env("hello");
        hoxorion::log::info("hello loaded");
    }
    void on_player_connect(int32_t player) override {
        hoxorion::log::info("player " + std::to_string(player) + " joined");
    }
};

// native Hello_Greet(const name[], out[], size = sizeof(out));
static size_t greet(const std::string &name, hoxorion::Buffer out) {
    out.write("Hello, " + name + "!");
    return name.size();
}

// native Hello_Divide(a, b); — a division by zero is logged with the script's line.
static int32_t divide(int32_t a, int32_t b) {
    if (b == 0) throw hoxorion::Error("division by zero");
    return a / b;
}

// Called by the plugin when the slow work finished — declared once, `forward` in the include.
inline const hoxorion::Callback<HxCell> hello_done{"OnHelloDone", "value",
                                                   "The slow work of Hello_Slow finished."};

// native Hello_Slow(value); — doubles it on a thread, then calls OnHelloDone(value).
static HxCell slow(hoxorion::Amx &amx, hoxorion::Args &args) {
    auto value = args.next_int();
    auto script = amx.id();
    if (!value || !script) return 0;
    std::thread([value = *value, script = *script] {
        HxCell result = value * 2; // the slow part
        hoxorion::post([result, script] {
            hoxorion::with_script(script, [result](hoxorion::Amx &amx) {
                hello_done(amx, result);
            });
        });
    }).detach();
    return 1;
}

HX_PLUGIN(Hello,
    HX_NATIVE_DOC("Hello_Greet", greet, "Writes \"Hello, <name>!\" into out."),
    HX_NATIVE("Hello_Divide", divide),
    HX_NATIVE("Hello_Slow", slow))

HX_CALLBACKS(hello_done)
HX_PLUGIN_INFO("hello", "0.1.0", "https://github.com/Hoxorion/hoxorion-sdk", "NullSablex")
