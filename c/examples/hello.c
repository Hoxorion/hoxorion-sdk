// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors
//
// An example plugin in C.

#include <hoxorion/plugin.h>

#include <stdio.h>

static const HxHostApi *host;

/* native Hello_Greet(const name[], out[], size = sizeof(out)); */
static HxCell greet(HxAmx *amx, const HxCell *params) {
    if (params[0] < 3) return 0;
    char name[64], message[96];
    int64_t length = host->get_string(amx, params[1], name, sizeof name);
    if (length < 0) return 0;
    snprintf(message, sizeof message, "Hello, %s!", name);
    host->set_string(amx, params[2], message, (uint32_t)params[3]);
    return (HxCell)length;
}

/* native Hello_Divide(a, b); */
static HxCell divide(HxAmx *amx, const HxCell *params) {
    HxCell a, b;
    if (!hx_arg(host, amx, params, 1, "Hello_Divide", &a) || !hx_arg(host, amx, params, 2, "Hello_Divide", &b))
        return 0;
    if (b == 0) {
        char where[256], line[320];
        hx_caller(host, amx, where, sizeof where);
        snprintf(line, sizeof line, "Hello_Divide: division by zero - %s", where);
        hx_log(host, 3, line);
        return 0;
    }
    return a / b;
}

/* What the server's `include` command reads: names and argument letters. */
static const HxNativeInfo natives[] = {
    {"Hello_Greet", "sB", "name,out", "Writes \"Hello, <name>!\" into out."},
    {"Hello_Divide", "ii", "a,b", "a / b; a division by zero is logged with the script's line."},
};

HX_EXPORT const HxNativeInfo *hoxorion_plugin_natives(uint32_t *count) {
    *count = sizeof natives / sizeof natives[0];
    return natives;
}

HX_PLUGIN_INFO("hello", "0.1.0", "https://github.com/Hoxorion/hoxorion-sdk", "NullSablex")

HX_EXPORT uint32_t hoxorion_plugin_abi_version(void) { return HX_ABI_VERSION; }

HX_EXPORT bool hoxorion_plugin_load(const HxHostApi *h) {
    if (!h || h->size < HX_HOST_API_BASE_SIZE) return false;
    host = h;
    hx_log(host, 2, "hello loaded");
    return true;
}

HX_EXPORT void hoxorion_plugin_amx_load(HxAmx *amx) {
    host->register_native(amx, "Hello_Greet", greet);
    host->register_native(amx, "Hello_Divide", divide);
}
