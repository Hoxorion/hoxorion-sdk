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
//   bool     hoxorion_plugin_filter(const char *name, const HxValue *args, uint32_t count);
//                asked before the scripts hear OnPlayerText, OnPlayerCommandText or
//                OnDialogResponse; false stops it, as a filterscript run first would (the
//                line is not sent, the command counts as handled)
//   const HxNativeInfo *hoxorion_plugin_natives(uint32_t *count);
//                what the natives are, for `hoxorion-server include` to write or check the
//                plugin's Pawn include (see HxNativeInfo)
//   const HxPluginInfo *hoxorion_plugin_info(void);
//                who the plugin is, for the server's banner (HX_PLUGIN_INFO writes it)
//   const HxNativeInfo *hoxorion_plugin_callbacks(uint32_t *count);
//                the callbacks it calls on the scripts, for the include's `forward`s
//
// Lifetimes (the README's "How long each pointer lives" has the whole table):
//   - the host table lives until the plugin unloads;
//   - a script handle is valid for the call it came in (or, from script(id), until the entry
//     point it was asked in returns). Kept past it, every function refuses it: keep the
//     script's id instead;
//   - what the plugin passes (text, HxValue, buffers) needs to live only for that call;
//   - the user of post/post_after is the plugin's until its task runs;
//   - HxPluginInfo and HxNativeInfo, with their strings, must live until the plugin unloads.
// Names (natives, callbacks, arguments) are Pawn names, at most 63 bytes, or are refused.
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

#ifdef __cplusplus
#define HX_EXTERN_C extern "C"
#else
#define HX_EXTERN_C
#endif

/* The SDK these headers are, as a plugin built with them reports it (HxPluginInfo). */
#define HX_SDK_VERSION "0.1.0"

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

/* The registers at a debug break, widened to 64 bits. `cip` is the break as a code offset:
 * locate() names its line. */
typedef struct HxRegisters {
    HxCell cip, frm, stk, hea, pri, alt;
} HxRegisters;

/* A debug hook: called at each line the script runs (compiled with -d2 or -d3), with the
 * script — lent for the call — and its registers. Returning false stops the script. */
typedef bool (*HxDebugHookFn)(HxAmx *amx, const HxRegisters *at, void *user);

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
    /* From inside a native: where the script called it, lines joined by '\n' (the native,
     * then function, file and line, then each caller; names and lines with -d3). Copied into
     * `cap` bytes at `buf`, NUL-terminated; returns the whole length, 0 outside a native, -1
     * for a bad script. Script thread only. Check HX_HAS(host, caller) first. */
    int64_t (*caller)(HxAmx *amx, char *buf, uint32_t cap);
    /* Calls `hook` with `user` at every line `amx` runs until removed (a debugger, a profiler,
     * a coverage tool); the same hook and user again replace it. Inside it, caller() gives
     * the chain to the line. Remove it in hoxorion_plugin_amx_unload at the latest. Script
     * thread only; check HX_HAS(host, add_debug_hook). */
    bool (*add_debug_hook)(HxAmx *amx, HxDebugHookFn hook, void *user);
    bool (*remove_debug_hook)(HxAmx *amx, HxDebugHookFn hook, void *user);
    /* "function (file:line)" of a code offset (HxRegisters.cip), copied as caller() does;
     * returns the whole length, 0 without debug information, -1 for a bad script. */
    int64_t (*locate)(HxAmx *amx, HxCell address, char *buf, uint32_t cap);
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
HX_STATIC_ASSERT(offsetof(HxHostApi, caller) == (8 + 16 * sizeof(void *) + 4 + sizeof(void *) - 1) / sizeof(void *) * sizeof(void *), "HxHostApi layout");
HX_STATIC_ASSERT(offsetof(HxHostApi, locate) == offsetof(HxHostApi, caller) + 3 * sizeof(void *), "HxHostApi layout");
HX_STATIC_ASSERT(sizeof(HxHostApi) == offsetof(HxHostApi, caller) + 4 * sizeof(void *), "HxHostApi layout");
HX_STATIC_ASSERT(sizeof(HxRegisters) == 48, "HxRegisters layout");

/* The part of HxHostApi every server provides: check `size` against this in
 * hoxorion_plugin_load, not sizeof(HxHostApi), so a plugin built against a newer header still
 * loads on an older server — and test each later field with HX_HAS before using it. */
#define HX_HOST_API_BASE_SIZE (offsetof(HxHostApi, plugin) + sizeof(uint32_t))

/* One native, described for hoxorion_plugin_natives — or one callback the plugin calls on
 * the scripts, for hoxorion_plugin_callbacks. `args` has one letter per argument: 'i' a value,
 * 'b' a bool, 'f' a Float:, 's' a string, 'B' a string written then its size, 'a' an array
 * (then its length, for a native), 'r' a reference. NULL: not described (its include line is
 * written without arguments and never checked). `params`: the argument names, comma-separated;
 * `doc`: its documentation, written above it in the include. Both may be NULL. */
typedef struct HxNativeInfo {
    const char *name;
    const char *args;
    const char *params;
    const char *doc;
} HxNativeInfo;

/* Who the plugin is, for the server's banner when it loads and for bug reports. Each field a
 * string or NULL, living as long as the plugin. HX_PLUGIN_INFO writes the export. */
typedef struct HxPluginInfo {
    const char *name;
    const char *version;
    const char *sdk_version;
    const char *repository;
    const char *authors;
} HxPluginInfo;

HX_STATIC_ASSERT(offsetof(HxPluginInfo, authors) == 4 * sizeof(void *), "HxPluginInfo layout");
HX_STATIC_ASSERT(sizeof(HxPluginInfo) == 5 * sizeof(void *), "HxPluginInfo layout");
HX_STATIC_ASSERT(sizeof(HxNativeInfo) == 4 * sizeof(void *), "HxNativeInfo layout");

/* Exports hoxorion_plugin_info: HX_PLUGIN_INFO("mysql", "1.2.0", "https://…", "Ana"). */
#define HX_PLUGIN_INFO(name, version, repository, authors)                                      \
    HX_EXTERN_C HX_EXPORT const HxPluginInfo *hoxorion_plugin_info(void) {                     \
        static const HxPluginInfo info = {name, version, HX_SDK_VERSION, repository, authors};  \
        return &info;                                                                          \
    }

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

/* From inside a native: where the script called it, as lines joined by '\n' (see
 * HxHostApi.caller), into `buf`. Returns the whole length; 0 outside a native or with a
 * server older than this call. */
static inline int64_t hx_caller(const HxHostApi *host, HxAmx *amx, char *buf, uint32_t cap) {
    if (cap > 0 && buf) buf[0] = '\0';
    if (!HX_HAS(host, caller)) return 0;
    return host->caller(amx, buf, cap);
}

/* Argument `position` (from 1) of a native into `*out`. A missing one is logged — the native,
 * the position, and where the script called it, which is the line to fix — and false comes
 * back; return 0 then:
 *
 *     HxCell a, b;
 *     if (!hx_arg(host, amx, params, 1, "C_Add", &a) || !hx_arg(host, amx, params, 2, "C_Add", &b))
 *         return 0;
 */
static inline bool hx_arg(const HxHostApi *host, HxAmx *amx, const HxCell *params,
                          uint32_t position, const char *native, HxCell *out) {
    if (params && position >= 1 && params[0] >= (HxCell)position) {
        *out = params[position];
        return true;
    }
    char where[512];
    hx_caller(host, amx, where, sizeof where);
    for (char *c = where; *c; ++c)
        if (*c == '\n') *c = ',';
    char line[768];
    int n = 0;
    const char *p = native ? native : "a native";
    /* Built by hand: snprintf would pull stdio into every plugin for one message. */
    while (*p && n < 200) line[n++] = *p++;
    const char *mid = ": argument ";
    for (p = mid; *p; ++p) line[n++] = *p;
    char digits[12];
    int d = 0;
    uint32_t v = position;
    do {
        digits[d++] = (char)('0' + v % 10);
        v /= 10;
    } while (v && d < 11);
    while (d) line[n++] = digits[--d];
    const char *tail = " is missing";
    for (p = tail; *p; ++p) line[n++] = *p;
    if (where[0]) {
        line[n++] = ' ';
        line[n++] = '-';
        line[n++] = ' ';
        for (p = where; *p && n < (int)sizeof line - 1; ++p) line[n++] = *p;
    }
    line[n] = '\0';
    hx_log(host, 0, line);
    return false;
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
