// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors
//
// The plugin tests/host.c drives, written against plugin.h alone.

#include <hoxorion/log_file.h>
#include <hoxorion/plugin.h>

#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static const HxHostApi *host;
static HxCell events;
static HxCell players;

/* Threads started by Test_Post, joined on unload so none outlives the plugin. */
#define MAX_THREADS 8
static pthread_t threads[MAX_THREADS];
static int thread_count;

/* native Test_Greet(const name[], out[], size = sizeof(out)); */
static HxCell greet(HxAmx *amx, const HxCell *params) {
    if (params[0] < 3) return 0;
    int64_t length = host->get_string(amx, params[1], NULL, 0);
    if (length < 0) return 0;
    char *name = malloc((size_t)length + 1);
    char *message = malloc((size_t)length + sizeof "Hello, !");
    HxCell result = 0;
    if (name && message && host->get_string(amx, params[1], name, (uint32_t)length + 1) == length) {
        snprintf(message, (size_t)length + sizeof "Hello, !", "Hello, %s!", name);
        if (host->set_string(amx, params[2], message, (uint32_t)params[3])) result = (HxCell)length;
    }
    free(name);
    free(message);
    return result;
}

/* native Test_Sum(values[], count); — their sum, and each one doubled in place. */
static HxCell sum(HxAmx *amx, const HxCell *params) {
    if (params[0] < 2 || params[2] < 0 || params[2] > 64) return 0;
    HxCell values[64], total = 0;
    uint32_t count = (uint32_t)params[2];
    if (!host->get_array(amx, params[1], values, count)) return 0;
    for (uint32_t i = 0; i < count; ++i) {
        total += values[i];
        values[i] *= 2;
    }
    return host->set_array(amx, params[1], values, count) ? total : 0;
}

/* native Test_Double(&value); */
static HxCell double_it(HxAmx *amx, const HxCell *params) {
    HxCell value;
    if (params[0] < 1 || !host->get_cell(amx, params[1], &value)) return 0;
    return host->set_cell(amx, params[1], value * 2);
}

/* native Test_Half(&Float:value); */
static HxCell half(HxAmx *amx, const HxCell *params) {
    HxCell cell;
    if (params[0] < 1 || !host->get_cell(amx, params[1], &cell)) return 0;
    uint32_t bits = host->cell_bits(amx);
    return host->set_cell(amx, params[1], hx_float_to_cell(hx_cell_to_float(cell, bits) / 2, bits));
}

/* native Test_CallHost(a, b); — Host_Add's sum plus the product it writes back. */
static HxCell call_host(HxAmx *amx, const HxCell *params) {
    if (params[0] < 2) return 0;
    HxCell product = 0, result = 0;
    char word[8] = {0};
    HxValue args[4] = {hx_cell(params[1]), hx_cell(params[2]), hx_out_cell(&product),
                       hx_out_string(word, sizeof word)};
    if (host->call_native(amx, "Host_Add", args, 4, &result) != HX_CALL_DONE) return 0;
    if (host->call_native(amx, "Missing", NULL, 0, &result) != HX_CALL_MISSING) return 0;
    return word[0] == 's' ? result + product : 0;
}

static HxCell events_seen(HxAmx *amx, const HxCell *params) {
    (void)amx;
    (void)params;
    return events;
}

static HxCell players_seen(HxAmx *amx, const HxCell *params) {
    (void)amx;
    (void)params;
    return players;
}

/* A posted task: calls OnDone with its value, if the script is still reachable. */
static void done(void *user) {
    HxCell *value = user;
    HxAmx *amx = host->script(0);
    if (amx) {
        HxValue arg = hx_cell(*value);
        HxCell result;
        host->call_public(amx, "OnDone", &arg, 1, &result);
    }
    free(value);
}

static bool post_value(uint32_t delay_ms, HxCell value) {
    HxCell *boxed = malloc(sizeof *boxed);
    if (!boxed) return false;
    *boxed = value;
    bool queued = delay_ms ? host->post_after(delay_ms, done, boxed) : host->post(done, boxed);
    if (!queued) free(boxed);
    return queued;
}

static void *worker(void *user) {
    HxCell *value = user;
    post_value(0, *value * 5);
    free(value);
    return NULL;
}

/* native Test_Post(value); — OnDone with 2v now, 3v later and 5v from another thread. */
static HxCell post_three(HxAmx *amx, const HxCell *params) {
    (void)amx;
    if (params[0] < 1 || thread_count == MAX_THREADS) return 0;
    HxCell v = params[1];
    HxCell *for_thread = malloc(sizeof *for_thread);
    if (!for_thread) return 0;
    *for_thread = v;
    if (pthread_create(&threads[thread_count], NULL, worker, for_thread) != 0) {
        free(for_thread);
        return 0;
    }
    ++thread_count;
    post_value(0, v * 2);
    post_value(20, v * 3);
    return 1;
}

/* native Test_Divide(a, b); — a missing argument is logged with where it was called. */
static HxCell divide(HxAmx *amx, const HxCell *params) {
    HxCell a, b;
    if (!hx_arg(host, amx, params, 1, "Test_Divide", &a) || !hx_arg(host, amx, params, 2, "Test_Divide", &b))
        return 0;
    return b ? a / b : 0;
}

/* native Test_LogFile(const path[]); — writes past two rotations, keeping two copies. */
static HxCell log_file(HxAmx *amx, const HxCell *params) {
    char path[512];
    if (params[0] < 1 || host->get_string(amx, params[1], path, sizeof path) < 0) return 0;
    HxLogFile file;
    if (!hx_log_file_open(&file, path, 4096, 2)) return 0;
    char line[200];
    memset(line, 'x', sizeof line - 1);
    line[sizeof line - 1] = '\0';
    for (int i = 0; i < 100; ++i) hx_log_to(host, &file, 2, line);
    hx_log_file_close(&file);
    return 1;
}

HX_EXPORT uint32_t hoxorion_plugin_abi_version(void) { return HX_ABI_VERSION; }

HX_EXPORT bool hoxorion_plugin_load(const HxHostApi *h) {
    if (!h || h->size < HX_HOST_API_BASE_SIZE) return false;
    host = h;
    hx_log(host, 2, "c test plugin loaded");
    return true;
}

HX_EXPORT void hoxorion_plugin_unload(void) {
    for (int i = 0; i < thread_count; ++i) pthread_join(threads[i], NULL);
    thread_count = 0;
}

HX_EXPORT void hoxorion_plugin_amx_load(HxAmx *amx) {
    host->register_native(amx, "Test_Greet", greet);
    host->register_native(amx, "Test_Sum", sum);
    host->register_native(amx, "Test_Double", double_it);
    host->register_native(amx, "Test_Half", half);
    host->register_native(amx, "Test_CallHost", call_host);
    host->register_native(amx, "Test_Events", events_seen);
    host->register_native(amx, "Test_Players", players_seen);
    host->register_native(amx, "Test_Post", post_three);
    host->register_native(amx, "Test_Divide", divide);
    host->register_native(amx, "Test_LogFile", log_file);
}

HX_EXPORT void hoxorion_plugin_amx_unload(HxAmx *amx) { (void)amx; }

HX_EXPORT void hoxorion_plugin_tick(void) {}

HX_EXPORT void hoxorion_plugin_player_connect(int32_t player) { players = player * 10; }

HX_EXPORT void hoxorion_plugin_player_disconnect(int32_t player, int32_t reason) {
    if (players == player * 10) players += reason;
}

HX_EXPORT void hoxorion_plugin_event(const char *name, const HxValue *args, uint32_t count) {
    if (!name) return;
    events += 1000;
    for (uint32_t i = 0; args && i < count; ++i)
        events += args[i].kind == HX_VALUE_CELL ? args[i].cell : (HxCell)args[i].len;
}
