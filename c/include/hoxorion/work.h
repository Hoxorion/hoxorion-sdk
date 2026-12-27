// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors
//
// Work off the script thread, and what comes with it, in C — the Rust SDK's `work`, `timer`,
// `handles` and `config` modules, its `Reply`, throttled logging and slow-native reports:
//
//   HxReply      a public of the script that called a native, called later from any thread
//   HxPool       threads of the plugin's own, bounded, with keyed lanes that keep order
//   HxTimer      once after a delay or again and again, on the script thread, cancellable
//   HxHandleMap  numbers a script keeps for values the plugin holds
//   HxConfig     settings from a .env file, the environment winning over it
//   hx_log_throttled, hx_native_done
//
//     static HxPool *pool;   // hx_pool_new(4, 256) in hoxorion_plugin_load
//
//     static void query_job(void *user) {
//         Query *q = user;
//         HxValue rows = hx_cell(run_query(q->sql));
//         hx_reply_send(host, &q->reply, &rows, 1);
//         free(q);
//     }
//
// Header-only. Threads are POSIX threads, or Windows threads on Windows (link -pthread on
// Linux). The state of hx_log_throttled lives in each file that includes this header.

#ifndef HOXORION_WORK_H
#define HOXORION_WORK_H

#include <hoxorion/plugin.h>

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifdef _WIN32
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <windows.h>
#else
#include <pthread.h>
#include <time.h>
#endif

#ifdef __cplusplus
extern "C" {
#endif

/* ── Threads, locks and counters, for both systems ─────────────────────────── */

#ifdef _WIN32
typedef SRWLOCK HxMutex;
typedef CONDITION_VARIABLE HxCond;
typedef HANDLE HxThread;
#define HX_MUTEX_INIT SRWLOCK_INIT
static inline void hx_mutex_init(HxMutex *m) { InitializeSRWLock(m); }
static inline void hx_mutex_lock(HxMutex *m) { AcquireSRWLockExclusive(m); }
static inline void hx_mutex_unlock(HxMutex *m) { ReleaseSRWLockExclusive(m); }
static inline void hx_mutex_destroy(HxMutex *m) { (void)m; }
static inline void hx_cond_init(HxCond *c) { InitializeConditionVariable(c); }
static inline void hx_cond_wait(HxCond *c, HxMutex *m) { SleepConditionVariableSRW(c, m, INFINITE, 0); }
static inline void hx_cond_signal(HxCond *c) { WakeConditionVariable(c); }
static inline void hx_cond_destroy(HxCond *c) { (void)c; }
static inline long hx_atomic_add(volatile long *v, long d) { return InterlockedExchangeAdd(v, d) + d; }
static inline long hx_atomic_load(volatile long *v) { return InterlockedCompareExchange(v, 0, 0); }
static inline void hx_atomic_store(volatile long *v, long x) { InterlockedExchange(v, x); }
static inline long hx_atomic_swap(volatile long *v, long x) { return InterlockedExchange(v, x); }
/* Microseconds and milliseconds from an arbitrary start, never going back. */
static inline uint64_t hx_now_us(void) {
    LARGE_INTEGER f, c;
    QueryPerformanceFrequency(&f);
    QueryPerformanceCounter(&c);
    return (uint64_t)(c.QuadPart / f.QuadPart) * 1000000u +
           (uint64_t)(c.QuadPart % f.QuadPart) * 1000000u / (uint64_t)f.QuadPart;
}
static inline uint64_t hx_now_ms(void) { return hx_now_us() / 1000u; }
#else
typedef pthread_mutex_t HxMutex;
typedef pthread_cond_t HxCond;
typedef pthread_t HxThread;
#define HX_MUTEX_INIT PTHREAD_MUTEX_INITIALIZER
static inline void hx_mutex_init(HxMutex *m) { pthread_mutex_init(m, NULL); }
static inline void hx_mutex_lock(HxMutex *m) { pthread_mutex_lock(m); }
static inline void hx_mutex_unlock(HxMutex *m) { pthread_mutex_unlock(m); }
static inline void hx_mutex_destroy(HxMutex *m) { pthread_mutex_destroy(m); }
static inline void hx_cond_init(HxCond *c) { pthread_cond_init(c, NULL); }
static inline void hx_cond_wait(HxCond *c, HxMutex *m) { pthread_cond_wait(c, m); }
static inline void hx_cond_signal(HxCond *c) { pthread_cond_signal(c); }
static inline void hx_cond_destroy(HxCond *c) { pthread_cond_destroy(c); }
static inline long hx_atomic_add(volatile long *v, long d) { return __atomic_add_fetch(v, d, __ATOMIC_ACQ_REL); }
static inline long hx_atomic_load(volatile long *v) { return __atomic_load_n(v, __ATOMIC_ACQUIRE); }
static inline void hx_atomic_store(volatile long *v, long x) { __atomic_store_n(v, x, __ATOMIC_RELEASE); }
static inline long hx_atomic_swap(volatile long *v, long x) { return __atomic_exchange_n(v, x, __ATOMIC_ACQ_REL); }
static inline uint64_t hx_now_us(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (uint64_t)t.tv_sec * 1000000u + (uint64_t)t.tv_nsec / 1000u;
}
static inline uint64_t hx_now_ms(void) { return hx_now_us() / 1000u; }
#endif

/* A copy of `text` made with malloc; NULL for NULL or no memory. */
static inline char *hx_strdup(const char *text) {
    if (!text) return NULL;
    size_t n = strlen(text) + 1;
    char *copy = (char *)malloc(n);
    if (copy) memcpy(copy, text, n);
    return copy;
}

/* ── Throttled logging ─────────────────────────────────────────────────────── */

#define HX_THROTTLE_KEYS 256

typedef struct HxThrottleSlot {
    char key[64];
    uint64_t last_ms;
    uint64_t held;
    int used;
} HxThrottleSlot;

static HxMutex hx_throttle_lock_ = HX_MUTEX_INIT;
static HxThrottleSlot hx_throttle_slots_[HX_THROTTLE_KEYS];

/* Logs `text` at `level`, at most once per `every_ms` for the same `key` (its first 63 bytes);
 * the lines in between are counted, and the next one logged says how many were held back.
 * For what can repeat at every tick without flooding the log. Any thread. */
static inline void hx_log_throttled(const HxHostApi *host, uint32_t level, const char *key,
                                    uint64_t every_ms, const char *text) {
    if (!host || !key || !text) return;
    uint64_t now = hx_now_ms(), held = 0;
    hx_mutex_lock(&hx_throttle_lock_);
    HxThrottleSlot *slot = NULL, *oldest = &hx_throttle_slots_[0];
    for (int i = 0; i < HX_THROTTLE_KEYS; ++i) {
        HxThrottleSlot *s = &hx_throttle_slots_[i];
        if (s->used && strncmp(s->key, key, sizeof s->key - 1) == 0) {
            slot = s;
            break;
        }
        if (!s->used || (oldest->used && s->last_ms < oldest->last_ms)) oldest = s;
    }
    if (slot && now - slot->last_ms < every_ms) {
        ++slot->held;
        hx_mutex_unlock(&hx_throttle_lock_);
        return;
    }
    if (slot) {
        held = slot->held;
    } else {
        slot = oldest;
        memset(slot, 0, sizeof *slot);
        strncpy(slot->key, key, sizeof slot->key - 1);
        slot->used = 1;
    }
    slot->last_ms = now;
    slot->held = 0;
    hx_mutex_unlock(&hx_throttle_lock_);
    if (!held) {
        hx_log(host, level, text);
        return;
    }
    size_t n = strlen(text);
    char *line = (char *)malloc(n + 48);
    if (!line) {
        hx_log(host, level, text);
        return;
    }
    memcpy(line, text, n);
    char digits[24];
    int d = 0;
    do {
        digits[d++] = (char)('0' + held % 10);
        held /= 10;
    } while (held);
    char *p = line + n;
    *p++ = ' ';
    *p++ = '(';
    while (d) *p++ = digits[--d];
    const char *tail = " more like it held back)";
    while (*tail) *p++ = *tail++;
    *p = '\0';
    hx_log(host, level, line);
    free(line);
}

/* ── Slow natives ──────────────────────────────────────────────────────────── */

/* Microseconds a native may hold the script thread; -1 until read from
 * HOXORION_PLUGIN_SLOW_NATIVE_MS (default 50 ms, 0 turns the reports off). */
static volatile long hx_slow_native_us_ = -1;

/* How long a native may run before hx_native_done reports it; 0 stops the reports. */
static inline void hx_set_slow_native_us(long us) { hx_atomic_store(&hx_slow_native_us_, us < 0 ? 0 : us); }

/* Reports the native `name`, started at `started_us` (hx_now_us()), when it held the script
 * thread past the limit — with where the script called it, at most once a minute each:
 *
 *     uint64_t t = hx_now_us();
 *     ... the native's work ...
 *     hx_native_done(host, amx, "Db_Query", t);
 */
static inline void hx_native_done(const HxHostApi *host, HxAmx *amx, const char *name,
                                  uint64_t started_us) {
    long limit = hx_atomic_load(&hx_slow_native_us_);
    if (limit < 0) {
        limit = 50000;
        const char *v = getenv("HOXORION_PLUGIN_SLOW_NATIVE_MS");
        if (v && *v) {
            char *end = NULL;
            long ms = strtol(v, &end, 10);
            if (end != v && ms >= 0) limit = ms * 1000;
        }
        hx_atomic_store(&hx_slow_native_us_, limit);
    }
    uint64_t took = hx_now_us() - started_us;
    if (limit == 0 || took < (uint64_t)limit || !name) return;
    char where[384];
    hx_caller(host, amx, where, sizeof where);
    for (char *c = where; *c; ++c)
        if (*c == '\n') *c = ',';
    char line[640];
    size_t n = 0;
    const char *parts[] = {"native ", name, " held the script thread for "};
    for (int i = 0; i < 3; ++i)
        for (const char *p = parts[i]; *p && n < 200; ++p) line[n++] = *p;
    char digits[24];
    int d = 0;
    uint64_t ms = took / 1000;
    do {
        digits[d++] = (char)('0' + ms % 10);
        ms /= 10;
    } while (ms);
    while (d) line[n++] = digits[--d];
    const char *tail = " ms; slow work belongs on a thread of the plugin's own (HxPool)";
    for (const char *p = tail; *p; ++p) line[n++] = *p;
    if (where[0]) {
        line[n++] = ' ';
        line[n++] = '-';
        line[n++] = ' ';
        for (const char *p = where; *p && n < sizeof line - 1; ++p) line[n++] = *p;
    }
    line[n] = '\0';
    hx_log_throttled(host, 1, name, 60000, line);
}

/* ── Reply ─────────────────────────────────────────────────────────────────── */

typedef struct HxReply {
    int32_t script;
    char name[64]; /* a public's name: Pawn names are at most 63 bytes */
} HxReply;

/* A reply to `amx`'s public `name`, to call later from any thread. False when the script
 * cannot be named, or the name is too long. */
static inline bool hx_reply_to(const HxHostApi *host, HxAmx *amx, const char *name, HxReply *out) {
    if (!host || !name || !out || strlen(name) >= sizeof out->name) return false;
    int32_t id = host->script_id(amx);
    if (id < 0) return false;
    out->script = id;
    strcpy(out->name, name);
    return true;
}

typedef struct HxReplyTask {
    const HxHostApi *host;
    HxReply reply;
    uint32_t count;
    HxValue args[1]; /* `count` of them, then the bytes of their strings and arrays */
} HxReplyTask;

static inline void hx_reply_run_(void *user) {
    HxReplyTask *t = (HxReplyTask *)user;
    HxAmx *amx = t->host->script(t->reply.script);
    if (amx) {
        HxCell result = 0;
        if (t->host->call_public(amx, t->reply.name, t->args, t->count, &result) == HX_CALL_FAILED)
            hx_log(t->host, 1, "a reply's public could not be called");
    }
    free(t);
}

/* Calls the reply's public with `args` at the next tick. Any thread. The arguments are copied
 * (strings and arrays included), so they may be freed at once; only HX_VALUE_CELL, _FLOAT,
 * _STRING and _ARRAY travel. False if one does not, or the server takes no tasks. */
static inline bool hx_reply_send(const HxHostApi *host, const HxReply *reply, const HxValue *args,
                                 uint32_t count) {
    if (!host || !reply || (count && !args)) return false;
    size_t bytes = 0;
    for (uint32_t i = 0; i < count; ++i) {
        switch (args[i].kind) {
        case HX_VALUE_CELL:
        case HX_VALUE_FLOAT: break;
        /* Each copy starts 8-aligned, so an array after a string is still read as cells. */
        case HX_VALUE_STRING: bytes += ((size_t)args[i].len + 7u) & ~(size_t)7u; break;
        case HX_VALUE_ARRAY: bytes += (size_t)args[i].len * sizeof(HxCell); break;
        default: return false;
        }
    }
    size_t head = sizeof(HxReplyTask) + (count ? count - 1 : 0) * sizeof(HxValue);
    head = (head + 7u) & ~(size_t)7u;
    HxReplyTask *t = (HxReplyTask *)malloc(head + bytes + 1);
    if (!t) return false;
    t->host = host;
    t->reply = *reply;
    t->count = count;
    unsigned char *data = (unsigned char *)t + head;
    for (uint32_t i = 0; i < count; ++i) {
        t->args[i] = args[i];
        size_t n = args[i].kind == HX_VALUE_STRING  ? args[i].len
                   : args[i].kind == HX_VALUE_ARRAY ? (size_t)args[i].len * sizeof(HxCell)
                                                    : 0;
        if (n) {
            memcpy(data, args[i].data, n);
            t->args[i].data = data;
            data += (n + 7u) & ~(size_t)7u;
        }
    }
    if (host->post(hx_reply_run_, t)) return true;
    free(t);
    return false;
}

/* ── Timers ────────────────────────────────────────────────────────────────── */

typedef void (*HxTimerFn)(void *user);

/* A timer started by hx_timer_after or hx_timer_every. The handle is the plugin's until it
 * calls hx_timer_cancel (which stops the timer) or hx_timer_release (which keeps it running);
 * after either, it must not be used. A timer still waiting when the server stops runs once
 * then, as every task does, and not again. */
typedef struct HxTimer {
    const HxHostApi *host;
    HxTimerFn fn;
    void *user;
    uint32_t interval_ms; /* 0: once */
    volatile long cancelled;
    volatile long refs; /* the plugin's handle, and the task waiting */
} HxTimer;

static inline void hx_timer_unref_(HxTimer *t) {
    if (hx_atomic_add(&t->refs, -1) == 0) free(t);
}

static inline void hx_timer_run_(void *user) {
    HxTimer *t = (HxTimer *)user;
    if (!hx_atomic_load(&t->cancelled)) {
        if (t->interval_ms == 0) hx_atomic_store(&t->cancelled, 1);
        t->fn(t->user);
        if (t->interval_ms && !hx_atomic_load(&t->cancelled) &&
            t->host->post_after(t->interval_ms, hx_timer_run_, t))
            return; /* the task's reference goes on with the next run */
        hx_atomic_store(&t->cancelled, 1);
    }
    hx_timer_unref_(t);
}

static inline HxTimer *hx_timer_start_(const HxHostApi *host, uint32_t delay_ms, uint32_t interval_ms,
                                       HxTimerFn fn, void *user) {
    if (!host || !fn) return NULL;
    HxTimer *t = (HxTimer *)calloc(1, sizeof *t);
    if (!t) return NULL;
    t->host = host;
    t->fn = fn;
    t->user = user;
    t->interval_ms = interval_ms;
    t->refs = 2;
    if (host->post_after(delay_ms, hx_timer_run_, t)) return t;
    free(t);
    return NULL;
}

/* Runs fn(user) once, `delay_ms` from now, on the script thread. NULL if the server takes no
 * tasks. */
static inline HxTimer *hx_timer_after(const HxHostApi *host, uint32_t delay_ms, HxTimerFn fn, void *user) {
    return hx_timer_start_(host, delay_ms, 0, fn, user);
}

/* Runs fn(user) every `interval_ms` (at least 1), the first time `interval_ms` from now, until
 * cancelled; the next run counts from the end of the one before. NULL if the server takes no
 * tasks. */
static inline HxTimer *hx_timer_every(const HxHostApi *host, uint32_t interval_ms, HxTimerFn fn, void *user) {
    if (interval_ms == 0) interval_ms = 1;
    return hx_timer_start_(host, interval_ms, interval_ms, fn, user);
}

/* Stops the timer (it does not run again, nor at all if it has not run yet) and gives the
 * handle back. Any thread. */
static inline void hx_timer_cancel(HxTimer *t) {
    if (!t) return;
    hx_atomic_store(&t->cancelled, 1);
    hx_timer_unref_(t);
}

/* Gives the handle back and leaves the timer running. */
static inline void hx_timer_release(HxTimer *t) {
    if (t) hx_timer_unref_(t);
}

/* ── Handles ───────────────────────────────────────────────────────────────── */

/* Values (pointers) by handle, a number a script keeps. Handles start at 1 (0 is "none"),
 * fit a 32-bit cell, and a removed one is not given again until every other number has been.
 * Zero-initialise it (`HxHandleMap m = {0};`); hx_handles_free when done. One thread at a
 * time. */
typedef struct HxHandleMap {
    HxCell *keys;   /* 0 empty, -1 removed */
    void **values;
    uint32_t capacity; /* a power of two */
    uint32_t count;
    uint32_t used; /* count + removed */
    HxCell next;
} HxHandleMap;

#define HX_HANDLE_LAST ((HxCell)2147483647)

static inline uint32_t hx_handles_slot_(const HxHandleMap *m, HxCell key) {
    uint64_t h = (uint64_t)key * 0x9E3779B97F4A7C15ull;
    return (uint32_t)(h >> 32) & (m->capacity - 1);
}

static inline bool hx_handles_grow_(HxHandleMap *m) {
    uint32_t capacity = m->capacity ? m->capacity * 2 : 16;
    if (m->count * 2 < m->capacity) capacity = m->capacity; /* only removed slots to clear */
    HxCell *keys = (HxCell *)calloc(capacity, sizeof *keys);
    void **values = (void **)calloc(capacity, sizeof *values);
    if (!keys || !values) {
        free(keys);
        free(values);
        return false;
    }
    HxHandleMap grown = {keys, values, capacity, 0, 0, m->next};
    for (uint32_t i = 0; i < m->capacity; ++i) {
        if (m->keys[i] <= 0) continue;
        uint32_t s = hx_handles_slot_(&grown, m->keys[i]);
        while (keys[s]) s = (s + 1) & (capacity - 1);
        keys[s] = m->keys[i];
        values[s] = m->values[i];
        ++grown.count;
    }
    grown.used = grown.count;
    free(m->keys);
    free(m->values);
    *m = grown;
    return true;
}

static inline uint32_t hx_handles_find_(const HxHandleMap *m, HxCell key) {
    if (!m->capacity || key <= 0) return UINT32_MAX;
    uint32_t s = hx_handles_slot_(m, key);
    for (uint32_t n = 0; n < m->capacity && m->keys[s]; ++n, s = (s + 1) & (m->capacity - 1))
        if (m->keys[s] == key) return s;
    return UINT32_MAX;
}

/* Keeps `value`; its handle, or 0 when out of memory or every handle is in use. */
static inline HxCell hx_handles_insert(HxHandleMap *m, void *value) {
    if (m->count >= (uint32_t)HX_HANDLE_LAST) return 0;
    if ((m->used + 1) * 4 > m->capacity * 3 && !hx_handles_grow_(m)) return 0;
    if (m->next <= 0) m->next = 1;
    while (hx_handles_find_(m, m->next) != UINT32_MAX) m->next = m->next >= HX_HANDLE_LAST ? 1 : m->next + 1;
    HxCell handle = m->next;
    m->next = handle >= HX_HANDLE_LAST ? 1 : handle + 1;
    uint32_t s = hx_handles_slot_(m, handle);
    while (m->keys[s] > 0) s = (s + 1) & (m->capacity - 1);
    if (m->keys[s] == 0) ++m->used;
    m->keys[s] = handle;
    m->values[s] = value;
    ++m->count;
    return handle;
}

/* The value behind `handle`; NULL when there is none. */
static inline void *hx_handles_get(const HxHandleMap *m, HxCell handle) {
    uint32_t s = hx_handles_find_(m, handle);
    return s == UINT32_MAX ? NULL : m->values[s];
}

/* Takes the value out; NULL when there was none. The handle means nothing after. */
static inline void *hx_handles_remove(HxHandleMap *m, HxCell handle) {
    uint32_t s = hx_handles_find_(m, handle);
    if (s == UINT32_MAX) return NULL;
    void *value = m->values[s];
    m->keys[s] = -1;
    m->values[s] = NULL;
    --m->count;
    return value;
}

static inline uint32_t hx_handles_count(const HxHandleMap *m) { return m->count; }

/* Frees the map's own memory; the values are the plugin's to free first. */
static inline void hx_handles_free(HxHandleMap *m) {
    free(m->keys);
    free(m->values);
    memset(m, 0, sizeof *m);
}

/* ── Pool ──────────────────────────────────────────────────────────────────── */

enum { HX_POOL_TAKEN = 0, HX_POOL_FULL = 1, HX_POOL_STOPPED = 2 };

typedef void (*HxJobFn)(void *user);

typedef struct HxPoolJob {
    HxJobFn fn;
    void *user;
} HxPoolJob;

typedef struct HxPoolLane {
    HxMutex lock;
    HxCond ready;
    HxPoolJob *jobs; /* a ring of `capacity` */
    uint32_t head, count, capacity;
    int stopping;
    int started;
    HxThread thread;
} HxPoolLane;

/* A fixed set of threads with a bounded queue each. Jobs given the same key run on the same
 * thread, one after another, in the order given. */
typedef struct HxPool {
    HxPoolLane *lanes;
    uint32_t threads, capacity;
    volatile long next;
} HxPool;

#ifdef _WIN32
static DWORD WINAPI hx_pool_work_(LPVOID arg)
#else
static void *hx_pool_work_(void *arg)
#endif
{
    HxPoolLane *lane = (HxPoolLane *)arg;
    for (;;) {
        hx_mutex_lock(&lane->lock);
        while (!lane->stopping && lane->count == 0) hx_cond_wait(&lane->ready, &lane->lock);
        if (lane->count == 0) {
            hx_mutex_unlock(&lane->lock);
            break;
        }
        HxPoolJob job = lane->jobs[lane->head];
        lane->head = (lane->head + 1) % lane->capacity;
        --lane->count;
        hx_mutex_unlock(&lane->lock);
        job.fn(job.user);
    }
#ifdef _WIN32
    return 0;
#else
    return NULL;
#endif
}

/* Stops the pool: the jobs already queued run, then the threads end; then frees it. */
static inline void hx_pool_free(HxPool *pool) {
    if (!pool) return;
    for (uint32_t i = 0; i < pool->threads; ++i) {
        HxPoolLane *lane = &pool->lanes[i];
        if (!lane->started) continue;
        hx_mutex_lock(&lane->lock);
        lane->stopping = 1;
        hx_cond_signal(&lane->ready);
        hx_mutex_unlock(&lane->lock);
    }
    for (uint32_t i = 0; i < pool->threads; ++i) {
        HxPoolLane *lane = &pool->lanes[i];
        if (!lane->started) continue;
#ifdef _WIN32
        WaitForSingleObject(lane->thread, INFINITE);
        CloseHandle(lane->thread);
#else
        pthread_join(lane->thread, NULL);
#endif
        hx_mutex_destroy(&lane->lock);
        hx_cond_destroy(&lane->ready);
        free(lane->jobs);
    }
    free(pool->lanes);
    free(pool);
}

/* `threads` threads, each holding at most `capacity` jobs waiting; both at least 1. NULL when
 * out of memory or a thread cannot start. */
static inline HxPool *hx_pool_new(uint32_t threads, uint32_t capacity) {
    if (!threads) threads = 1;
    if (!capacity) capacity = 1;
    HxPool *pool = (HxPool *)calloc(1, sizeof *pool);
    if (!pool) return NULL;
    pool->lanes = (HxPoolLane *)calloc(threads, sizeof *pool->lanes);
    if (!pool->lanes) {
        free(pool);
        return NULL;
    }
    pool->threads = threads;
    pool->capacity = capacity;
    for (uint32_t i = 0; i < threads; ++i) {
        HxPoolLane *lane = &pool->lanes[i];
        lane->jobs = (HxPoolJob *)calloc(capacity, sizeof *lane->jobs);
        if (!lane->jobs) {
            hx_pool_free(pool);
            return NULL;
        }
        hx_mutex_init(&lane->lock);
        hx_cond_init(&lane->ready);
        lane->capacity = capacity;
        lane->started = 1;
#ifdef _WIN32
        lane->thread = CreateThread(NULL, 0, hx_pool_work_, lane, 0, NULL);
        bool ok = lane->thread != NULL;
#else
        bool ok = pthread_create(&lane->thread, NULL, hx_pool_work_, lane) == 0;
#endif
        if (!ok) {
            lane->started = 0;
            hx_mutex_destroy(&lane->lock);
            hx_cond_destroy(&lane->ready);
            free(lane->jobs);
            lane->jobs = NULL;
            hx_pool_free(pool);
            return NULL;
        }
    }
    return pool;
}

static inline int hx_pool_give_(HxPool *pool, uint32_t index, HxJobFn fn, void *user) {
    HxPoolLane *lane = &pool->lanes[index];
    hx_mutex_lock(&lane->lock);
    int outcome = HX_POOL_TAKEN;
    if (lane->stopping) {
        outcome = HX_POOL_STOPPED;
    } else if (lane->count >= lane->capacity) {
        outcome = HX_POOL_FULL;
    } else {
        HxPoolJob job = {fn, user};
        lane->jobs[(lane->head + lane->count) % lane->capacity] = job;
        ++lane->count;
        hx_cond_signal(&lane->ready);
    }
    hx_mutex_unlock(&lane->lock);
    return outcome;
}

/* Runs fn(user) on the first thread with room. HX_POOL_TAKEN, or HX_POOL_FULL /
 * HX_POOL_STOPPED and the job is not run (`user` is still the plugin's). */
static inline int hx_pool_run(HxPool *pool, HxJobFn fn, void *user) {
    if (!pool || !fn) return HX_POOL_STOPPED;
    uint32_t start = (uint32_t)hx_atomic_add(&pool->next, 1);
    int full = 0;
    for (uint32_t i = 0; i < pool->threads; ++i) {
        int o = hx_pool_give_(pool, (start + i) % pool->threads, fn, user);
        if (o == HX_POOL_TAKEN) return o;
        full |= o == HX_POOL_FULL;
    }
    return full ? HX_POOL_FULL : HX_POOL_STOPPED;
}

/* Runs fn(user) on the thread `key` maps to: same key, same thread, in order. HX_POOL_FULL when
 * that thread holds `capacity` jobs (the job does not move to another). */
static inline int hx_pool_run_keyed(HxPool *pool, uint64_t key, HxJobFn fn, void *user) {
    if (!pool || !fn) return HX_POOL_STOPPED;
    uint64_t h = key * 0x9E3779B97F4A7C15ull;
    return hx_pool_give_(pool, (uint32_t)((h >> 32) % pool->threads), fn, user);
}

/* ── Config ────────────────────────────────────────────────────────────────── */

/* Settings from a .env file: `KEY=value` a line, `#` comments, `export` read as nothing,
 * double quotes with \n \t \" \\, single quotes taken as written. A variable of the same name
 * in the environment wins over the file. Zero-initialise it; hx_config_free when done. */
typedef struct HxConfig {
    char **keys;
    char **values;
    uint32_t count, capacity;
    uint32_t error_line;      /* set by a failed parse or load: the line, from 1; 0 the file */
    const char *error_reason; /* a literal */
} HxConfig;

static inline void hx_config_free(HxConfig *c) {
    for (uint32_t i = 0; i < c->count; ++i) {
        free(c->keys[i]);
        free(c->values[i]);
    }
    free(c->keys);
    free(c->values);
    memset(c, 0, sizeof *c);
}

static inline bool hx_config_set_(HxConfig *c, const char *key, size_t key_len, char *value) {
    for (uint32_t i = 0; i < c->count; ++i) {
        if (strlen(c->keys[i]) == key_len && memcmp(c->keys[i], key, key_len) == 0) {
            free(c->values[i]);
            c->values[i] = value;
            return true;
        }
    }
    if (c->count == c->capacity) {
        uint32_t capacity = c->capacity ? c->capacity * 2 : 8;
        char **keys = (char **)realloc(c->keys, capacity * sizeof *keys);
        if (!keys) return false;
        c->keys = keys;
        char **values = (char **)realloc(c->values, capacity * sizeof *values);
        if (!values) return false;
        c->values = values;
        c->capacity = capacity;
    }
    char *k = (char *)malloc(key_len + 1);
    if (!k) return false;
    memcpy(k, key, key_len);
    k[key_len] = '\0';
    c->keys[c->count] = k;
    c->values[c->count] = value;
    ++c->count;
    return true;
}

static inline int hx_config_space_(char ch) { return ch == ' ' || ch == '\t' || ch == '\r'; }
static inline int hx_config_alpha_(char ch) { return (ch >= 'a' && ch <= 'z') || (ch >= 'A' && ch <= 'Z') || ch == '_'; }
static inline int hx_config_word_(char ch) { return hx_config_alpha_(ch) || (ch >= '0' && ch <= '9') || ch == '.'; }

/* Whether only blanks or a comment are left in [p, end). */
static inline int hx_config_rest_ok_(const char *p, const char *end) {
    while (p < end && hx_config_space_(*p)) ++p;
    return p == end || *p == '#';
}

/* Reads settings from `text` (`len` bytes) into `c`, adding to what it holds. False at the
 * first wrong line, with error_line and error_reason set. */
static inline bool hx_config_parse(HxConfig *c, const char *text, size_t len) {
    const char *p = text, *stop = text + len;
    uint32_t line = 0;
    while (p < stop) {
        ++line;
        const char *end = (const char *)memchr(p, '\n', (size_t)(stop - p));
        if (!end) end = stop;
        const char *s = p, *e = end;
        p = end < stop ? end + 1 : stop;
        while (s < e && hx_config_space_(*s)) ++s;
        while (e > s && hx_config_space_(e[-1])) --e;
        if (s == e || *s == '#') continue;
        if (e - s > 7 && memcmp(s, "export ", 7) == 0)
            for (s += 7; s < e && hx_config_space_(*s);) ++s;
        const char *eq = (const char *)memchr(s, '=', (size_t)(e - s));
        c->error_line = line;
        if (!eq) return c->error_reason = "no `=`", false;
        const char *ks = s, *ke = eq;
        while (ke > ks && hx_config_space_(ke[-1])) --ke;
        int key_ok = ke > ks && hx_config_alpha_(*ks);
        for (const char *k = ks; key_ok && k < ke; ++k) key_ok = hx_config_word_(*k);
        if (!key_ok) return c->error_reason = "a key is letters, digits, `_` and `.`", false;
        const char *v = eq + 1;
        while (v < e && hx_config_space_(*v)) ++v;
        char *value = (char *)malloc((size_t)(e - v) + 1);
        if (!value) return c->error_reason = "out of memory", false;
        size_t n = 0;
        if (v < e && *v == '"') {
            const char *q = v + 1;
            int closed = 0;
            for (; q < e; ++q) {
                if (*q == '"') {
                    closed = 1;
                    break;
                }
                if (*q == '\\') {
                    if (++q == e) {
                        free(value);
                        return c->error_reason = "a `\\` at the end", false;
                    }
                    value[n++] = *q == 'n' ? '\n' : *q == 't' ? '\t' : *q == 'r' ? '\r' : *q;
                } else {
                    value[n++] = *q;
                }
            }
            if (!closed || !hx_config_rest_ok_(q + 1, e)) {
                free(value);
                return c->error_reason = closed ? "text after the closing quote" : "an unclosed `\"`", false;
            }
        } else if (v < e && *v == '\'') {
            const char *q = (const char *)memchr(v + 1, '\'', (size_t)(e - v - 1));
            if (!q || !hx_config_rest_ok_(q + 1, e)) {
                free(value);
                return c->error_reason = q ? "text after the closing quote" : "an unclosed `'`", false;
            }
            n = (size_t)(q - v - 1);
            memcpy(value, v + 1, n);
        } else {
            const char *ve = v;
            while (ve < e && !(ve[0] == ' ' && ve + 1 < e && ve[1] == '#')) ++ve;
            while (ve > v && hx_config_space_(ve[-1])) --ve;
            n = (size_t)(ve - v);
            memcpy(value, v, n);
        }
        value[n] = '\0';
        if (!hx_config_set_(c, ks, (size_t)(ke - ks), value)) {
            free(value);
            return c->error_reason = "out of memory", false;
        }
    }
    c->error_line = 0;
    c->error_reason = NULL;
    return true;
}

/* Reads the file `path` into `c`. False (error_line 0) when it cannot be read. */
static inline bool hx_config_load(HxConfig *c, const char *path) {
#ifdef _WIN32
    FILE *f = NULL;
    if (fopen_s(&f, path, "rb") != 0) f = NULL;
#else
    FILE *f = fopen(path, "rb");
#endif
    if (!f) {
        c->error_line = 0;
        c->error_reason = "the file cannot be read";
        return false;
    }
    size_t cap = 4096, len = 0;
    char *text = (char *)malloc(cap);
    while (text) {
        len += fread(text + len, 1, cap - len, f);
        if (len < cap) break;
        char *more = (char *)realloc(text, cap * 2);
        if (!more) {
            free(text);
            text = NULL;
            break;
        }
        text = more;
        cap *= 2;
    }
    int failed = ferror(f);
    fclose(f);
    if (!text || failed) {
        free(text);
        c->error_line = 0;
        c->error_reason = "the file cannot be read";
        return false;
    }
    bool ok = hx_config_parse(c, text, len);
    free(text);
    return ok;
}

/* The setting `key`: the environment's, or else the file's; NULL when neither has it. The
 * text is valid until the config is freed or the environment changes. */
static inline const char *hx_config_get(const HxConfig *c, const char *key) {
    const char *env = getenv(key);
    if (env) return env;
    for (uint32_t i = 0; i < c->count; ++i)
        if (strcmp(c->keys[i], key) == 0) return c->values[i];
    return NULL;
}

#ifdef __cplusplus
}
#endif

#endif /* HOXORION_WORK_H */
