// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors
//
// The Hoxorion plugin contract, in C.
//
// The same contract as the Rust SDK (rust/src/lib.rs in this repository), field for field: a plugin
// written against this header and one written in Rust load the same way, and the server
// cannot tell them apart. A test in the server builds a plugin from this header and loads
// it, so the two cannot drift apart unnoticed.
//
// A plugin exports, with C linkage:
//
//   uint32_t hoxorion_plugin_abi_version(void);           required: return HX_ABI_VERSION
//   bool     hoxorion_plugin_load(const HxHostApi *host);  required: keep `host`
//   void     hoxorion_plugin_unload(void);
//   void     hoxorion_plugin_amx_load(HxAmx *amx);         register natives here
//   void     hoxorion_plugin_amx_unload(HxAmx *amx);
//   void     hoxorion_plugin_tick(void);
//   void     hoxorion_plugin_player_connect(int32_t player);
//   void     hoxorion_plugin_player_disconnect(int32_t player, int32_t reason);
//   void     hoxorion_plugin_event(const char *name, const HxValue *args, uint32_t count);
//                any callback the server raises, with its arguments (CELL or STRING);
//                it only observes
//
// HX_EXPORT marks them. Every function in the host table may be called only on the
// server's script thread (inside a native or one of the functions above), except `post`
// and `log`, which any thread may call.
//
// Unlike the Rust SDK, nothing here catches a C++ exception for you: one that escapes an
// exported function or a native is undefined behaviour. plugin.hpp catches them.

#ifndef HOXORION_PLUGIN_H
#define HOXORION_PLUGIN_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

#ifdef __cplusplus
extern "C" {
#endif

/* The contract version. The server refuses a plugin that reports another. */
#define HX_ABI_VERSION 1u

#if defined(_WIN32)
#define HX_EXPORT __declspec(dllexport)
#else
#define HX_EXPORT __attribute__((visibility("default")))
#endif

/* A cell as it crosses the boundary: always 64 bits, whatever the script's width. */
typedef int64_t HxCell;

/* A loaded script. Opaque; valid only for the call it was handed to you in. */
typedef struct HxAmx HxAmx;

/* A native. params[0] is the argument COUNT; params[1..count] the arguments. */
typedef HxCell (*HxNativeFn)(HxAmx *amx, const HxCell *params);

/* What an HxValue holds. */
enum {
    HX_VALUE_CELL = 0,       /* an integer in `cell` */
    HX_VALUE_FLOAT = 1,      /* a float in `real`, encoded for the script by the server */
    HX_VALUE_STRING = 2,     /* `data`: `len` bytes of UTF-8, no NUL needed */
    HX_VALUE_ARRAY = 3,      /* `data`: `len` cells */
    HX_VALUE_OUT_CELL = 4,   /* `data`: an HxCell the script's value is written to */
    HX_VALUE_OUT_FLOAT = 5,  /* `data`: a double the script's value is written to */
    HX_VALUE_OUT_STRING = 6, /* `data`: a buffer of `len` bytes, written NUL-terminated */
    HX_VALUE_OUT_ARRAY = 7   /* `data`: `len` cells, written back */
};

/* One argument to a public or a native called from a plugin. */
typedef struct HxValue {
    uint32_t kind;
    uint32_t len;
    HxCell cell;
    double real;
    void *data;
} HxValue;

/* What call_public and call_native report. */
enum {
    HX_CALL_DONE = 1,    /* it ran; its result is in `*result` */
    HX_CALL_MISSING = 0, /* no such public or native — not an error */
    HX_CALL_FAILED = -1  /* it was there and failed */
};

/* Why a player left. */
enum { HX_LEAVE_TIMEOUT = 0, HX_LEAVE_QUIT = 1, HX_LEAVE_KICKED = 2 };

/* A task for the script thread. */
typedef void (*HxPostFn)(void *user);

/* The table the server hands a plugin on load. Append-only: `size` says how much of it
 * this server built, and a field past it must not be used (see HX_HAS). */
typedef struct HxHostApi {
    uint32_t abi_version;
    uint32_t size;
    bool (*register_native)(HxAmx *amx, const char *name, HxNativeFn func);
    int32_t (*call_public)(HxAmx *amx, const char *name, HxValue *args, uint32_t count,
                           HxCell *result);
    int32_t (*call_native)(HxAmx *amx, const char *name, HxValue *args, uint32_t count,
                           HxCell *result);
    bool (*get_cell)(HxAmx *amx, HxCell addr, HxCell *out);
    bool (*set_cell)(HxAmx *amx, HxCell addr, HxCell value);
    /* Returns the string's WHOLE length in bytes (-1 on failure); `buf` may be NULL with
     * `cap` 0 to ask only the length. */
    int64_t (*get_string)(HxAmx *amx, HxCell addr, char *buf, uint32_t cap);
    bool (*set_string)(HxAmx *amx, HxCell addr, const char *text, uint32_t max_cells);
    bool (*get_array)(HxAmx *amx, HxCell addr, HxCell *out, uint32_t count);
    bool (*set_array)(HxAmx *amx, HxCell addr, const HxCell *values, uint32_t count);
    uint32_t (*cell_bits)(HxAmx *amx);
    int32_t (*script_id)(HxAmx *amx);
    HxAmx *(*script)(int32_t id);
    uint32_t (*script_count)(void);
    /* Any thread. Every task taken runs exactly once — one still queued when the server stops
     * runs then, before unload, with no script reachable — so `user` is always given back. */
    bool (*post)(HxPostFn run, void *user);
    /* Any thread. `plugin` is this table's own `plugin` field, so the line goes out under
     * this plugin's name; level 0 error .. 3 debug. hx_log() fills it in. */
    void (*log)(uint32_t plugin, uint32_t level, const char *text);
    /* post, run no sooner than `delay_ms` from now. Any thread; the same rule holds. */
    bool (*post_after)(uint32_t delay_ms, HxPostFn run, void *user);
    /* Who this table was given to: each plugin gets its own. */
    uint32_t plugin;
    /* Fields added later go here, at the end. */
} HxHostApi;

/* Whether `host` has `field` — for a field added after the one you were built against. */
#define HX_HAS(host, field) \
    (offsetof(HxHostApi, field) + sizeof(((HxHostApi *)0)->field) <= (size_t)(host)->size)

/* The layout the server and the Rust SDK use. A mismatch fails the build here. */
#if defined(__cplusplus)
#define HX_STATIC_ASSERT static_assert
#else
#define HX_STATIC_ASSERT _Static_assert
#endif
HX_STATIC_ASSERT(sizeof(HxCell) == 8, "a boundary cell is 64 bits");
HX_STATIC_ASSERT(offsetof(HxValue, cell) == 8, "HxValue layout");
HX_STATIC_ASSERT(offsetof(HxValue, real) == 16, "HxValue layout");
HX_STATIC_ASSERT(offsetof(HxValue, data) == 24, "HxValue layout");
HX_STATIC_ASSERT(sizeof(HxValue) == 32, "HxValue layout");
HX_STATIC_ASSERT(offsetof(HxHostApi, register_native) == 8, "HxHostApi layout");
HX_STATIC_ASSERT(offsetof(HxHostApi, log) == 8 + 14 * sizeof(void *), "HxHostApi layout");
HX_STATIC_ASSERT(offsetof(HxHostApi, post_after) == 8 + 15 * sizeof(void *), "HxHostApi layout");
HX_STATIC_ASSERT(offsetof(HxHostApi, plugin) == 8 + 16 * sizeof(void *), "HxHostApi layout");
HX_STATIC_ASSERT(sizeof(HxHostApi) == (8 + 16 * sizeof(void *) + 4 + sizeof(void *) - 1) / sizeof(void *) * sizeof(void *), "HxHostApi layout");

/* A log line under this plugin's name. */
static inline void hx_log(const HxHostApi *host, uint32_t level, const char *text) {
    host->log(host->plugin, level, text);
}

/* A float as a script of `bits` keeps it in a cell: a float's bits in a 32-bit script, a
 * double's in a 64-bit one. Return this from a native whose Pawn result is Float:. */
static inline HxCell hx_float_to_cell(double value, uint32_t bits) {
    if (bits == 64) {
        int64_t cell;
        memcpy(&cell, &value, sizeof cell);
        return cell;
    }
    float narrow = (float)value;
    int32_t cell;
    memcpy(&cell, &narrow, sizeof cell);
    return (HxCell)cell;
}

/* A cell of `bits` holding a float, decoded. Reinterprets the bits, never converts. */
static inline double hx_cell_to_float(HxCell cell, uint32_t bits) {
    if (bits == 64) {
        double value;
        memcpy(&value, &cell, sizeof value);
        return value;
    }
    int32_t low = (int32_t)cell;
    float value;
    memcpy(&value, &low, sizeof value);
    return (double)value;
}

/* Builders for HxValue. */
static inline HxValue hx_cell(HxCell v) {
    HxValue x = {HX_VALUE_CELL, 0, v, 0.0, NULL};
    return x;
}
static inline HxValue hx_float(double v) {
    HxValue x = {HX_VALUE_FLOAT, 0, 0, v, NULL};
    return x;
}
/* A NULL `text` is the empty string, not a strlen(NULL). */
static inline HxValue hx_string(const char *text) {
    HxValue x = {HX_VALUE_STRING, text ? (uint32_t)strlen(text) : 0u, 0, 0.0, (void *)text};
    return x;
}
static inline HxValue hx_array(const HxCell *values, uint32_t count) {
    HxValue x = {HX_VALUE_ARRAY, count, 0, 0.0, (void *)values};
    return x;
}
static inline HxValue hx_out_cell(HxCell *out) {
    HxValue x = {HX_VALUE_OUT_CELL, 0, 0, 0.0, out};
    return x;
}
static inline HxValue hx_out_float(double *out) {
    HxValue x = {HX_VALUE_OUT_FLOAT, 0, 0, 0.0, out};
    return x;
}
static inline HxValue hx_out_string(char *buf, uint32_t cap) {
    HxValue x = {HX_VALUE_OUT_STRING, cap, 0, 0.0, buf};
    return x;
}
static inline HxValue hx_out_array(HxCell *values, uint32_t count) {
    HxValue x = {HX_VALUE_OUT_ARRAY, count, 0, 0.0, values};
    return x;
}

#ifdef __cplusplus
}
#endif

#endif /* HOXORION_PLUGIN_H */
