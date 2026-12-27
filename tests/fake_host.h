// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors
//
// A smallest server for work_test.c and work_test.cpp: one script (id 0), a task queue with
// due times that any thread may post to, the publics it was called with, and every log line.

#ifndef HOXORION_FAKE_HOST_H
#define HOXORION_FAKE_HOST_H

#include <hoxorion/work.h>

#include <stdio.h>

#ifdef __cplusplus
extern "C" {
#endif

#define FAKE_MAX 4096

typedef struct FakeTask {
    uint64_t due_ms;
    HxPostFn run;
    void *user;
} FakeTask;

static HxMutex fake_lock = HX_MUTEX_INIT;
static FakeTask fake_tasks[FAKE_MAX];
static int fake_task_count;
static char fake_logs[FAKE_MAX][256];
static int fake_log_count;
static char fake_calls[FAKE_MAX][256]; /* "Name i:7 s:rows a:1,2" */
static int fake_call_count;
static HxAmx *const fake_script = (HxAmx *)0x1000;

static void fake_log(uint32_t plugin, uint32_t level, const char *text) {
    (void)plugin;
    (void)level;
    hx_mutex_lock(&fake_lock);
    if (fake_log_count < FAKE_MAX) {
        strncpy(fake_logs[fake_log_count], text, 255);
        fake_logs[fake_log_count][255] = '\0';
        ++fake_log_count;
    }
    hx_mutex_unlock(&fake_lock);
}

static bool fake_post_after(uint32_t delay_ms, HxPostFn run, void *user) {
    hx_mutex_lock(&fake_lock);
    bool ok = fake_task_count < FAKE_MAX;
    if (ok) {
        FakeTask t = {hx_now_ms() + delay_ms, run, user};
        fake_tasks[fake_task_count++] = t;
    }
    hx_mutex_unlock(&fake_lock);
    return ok;
}

static bool fake_post(HxPostFn run, void *user) { return fake_post_after(0, run, user); }

static int32_t fake_script_id(HxAmx *amx) { return amx == fake_script ? 0 : -1; }
static HxAmx *fake_script_of(int32_t id) { return id == 0 ? fake_script : NULL; }

static int32_t fake_call_public(HxAmx *amx, const char *name, HxValue *args, uint32_t count,
                                HxCell *result) {
    (void)amx;
    char line[256];
    int n = snprintf(line, sizeof line, "%s", name);
    for (uint32_t i = 0; i < count && n < (int)sizeof line - 32; ++i) {
        const HxValue *a = &args[i];
        if (a->kind == HX_VALUE_CELL) n += snprintf(line + n, sizeof line - (size_t)n, " i:%lld", (long long)a->cell);
        else if (a->kind == HX_VALUE_FLOAT) n += snprintf(line + n, sizeof line - (size_t)n, " f:%g", a->real);
        else if (a->kind == HX_VALUE_STRING)
            n += snprintf(line + n, sizeof line - (size_t)n, " s:%.*s", (int)a->len, (const char *)a->data);
        else if (a->kind == HX_VALUE_ARRAY) {
            n += snprintf(line + n, sizeof line - (size_t)n, " a:");
            for (uint32_t j = 0; j < a->len; ++j)
                n += snprintf(line + n, sizeof line - (size_t)n, j ? ",%lld" : "%lld", (long long)((const HxCell *)a->data)[j]);
        }
    }
    hx_mutex_lock(&fake_lock);
    if (fake_call_count < FAKE_MAX) strcpy(fake_calls[fake_call_count++], line);
    hx_mutex_unlock(&fake_lock);
    *result = 1;
    return HX_CALL_DONE;
}

static int64_t fake_caller(HxAmx *amx, char *buf, uint32_t cap) {
    (void)amx;
    const char *text = "Slow_Native\nrun (work.pwn:3)";
    size_t n = strlen(text);
    if (cap) {
        size_t m = n < cap - 1 ? n : cap - 1;
        memcpy(buf, text, m);
        buf[m] = '\0';
    }
    return (int64_t)n;
}

static HxHostApi fake_host_table(void) {
    HxHostApi h;
    memset(&h, 0, sizeof h);
    h.size = (uint32_t)sizeof h;
    h.call_public = fake_call_public;
    h.script_id = fake_script_id;
    h.script = fake_script_of;
    h.post = fake_post;
    h.log = fake_log;
    h.post_after = fake_post_after;
    h.caller = fake_caller;
    return h;
}

/* Runs the tasks due by `now_ms`, as a tick would; how many ran. */
static int fake_run_until(uint64_t now_ms) {
    FakeTask due[FAKE_MAX];
    int count = 0;
    hx_mutex_lock(&fake_lock);
    int kept = 0;
    for (int i = 0; i < fake_task_count; ++i) {
        if (fake_tasks[i].due_ms <= now_ms) due[count++] = fake_tasks[i];
        else fake_tasks[kept++] = fake_tasks[i];
    }
    fake_task_count = kept;
    hx_mutex_unlock(&fake_lock);
    for (int i = 0; i < count; ++i) due[i].run(due[i].user);
    return count;
}

static int fake_tick(void) { return fake_run_until(hx_now_ms()); }
static int fake_run_all(void) {
    int total = 0, ran;
    while ((ran = fake_run_until(UINT64_MAX)) > 0) total += ran;
    return total;
}

static int fake_logged(const char *part) {
    int found = 0;
    hx_mutex_lock(&fake_lock);
    for (int i = 0; i < fake_log_count; ++i) found += strstr(fake_logs[i], part) != NULL;
    hx_mutex_unlock(&fake_lock);
    return found;
}

static void fake_sleep_ms(unsigned ms) {
#ifdef _WIN32
    Sleep(ms);
#else
    struct timespec t = {(time_t)(ms / 1000), (long)(ms % 1000) * 1000000L};
    nanosleep(&t, NULL);
#endif
}

#define CHECK(cond)                                                                 \
    do {                                                                            \
        if (!(cond)) {                                                              \
            fprintf(stderr, "%s:%d: check failed: %s\n", __FILE__, __LINE__, #cond); \
            return 1;                                                               \
        }                                                                           \
    } while (0)

#ifdef __cplusplus
}
#endif

#endif
