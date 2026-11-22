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

HX_EXPORT uint32_t hoxorion_plugin_abi_version(void) { return HX_ABI_VERSION; }

HX_EXPORT bool hoxorion_plugin_load(const HxHostApi *h) {
    if (!h || h->size < sizeof(HxHostApi)) return false;
    host = h;
    hx_log(host, 2, "hello loaded");
    return true;
}

HX_EXPORT void hoxorion_plugin_amx_load(HxAmx *amx) {
    host->register_native(amx, "Hello_Greet", greet);
}
