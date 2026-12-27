// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors
//
// work.h against a smallest server (fake_host.h), under the sanitizers: replies, the pool
// and its keyed order, timers, handles, throttled lines, slow natives and .env settings.

#include "fake_host.h"

static HxHostApi host;

/* ── Reply ── */
static int reply_test(void) {
    HxReply reply;
    CHECK(hx_reply_to(&host, fake_script, "OnDone", &reply));
    HxCell cells[2] = {1, 2};
    char text[8] = "rows";
    HxValue args[3] = {hx_cell(7), hx_string(text), hx_array(cells, 2)};
    CHECK(hx_reply_send(&host, &reply, args, 3));
    /* The arguments were copied: changing them now changes nothing. */
    text[0] = 'X';
    cells[0] = 99;
    HxCell out;
    HxValue wrong = hx_out_cell(&out);
    CHECK(!hx_reply_send(&host, &reply, &wrong, 1));
    CHECK(fake_call_count == 0);
    CHECK(fake_tick() == 1);
    CHECK(fake_call_count == 1);
    CHECK(strcmp(fake_calls[0], "OnDone i:7 s:rows a:1,2") == 0);
    return 0;
}

/* ── Pool ── */
typedef struct Order {
    HxMutex lock;
    int seen[200];
    int count;
} Order;
static Order order = {HX_MUTEX_INIT, {0}, 0};
typedef struct Step {
    int i;
} Step;
static void record(void *user) {
    Step *s = (Step *)user;
    hx_mutex_lock(&order.lock);
    order.seen[order.count++] = s->i;
    hx_mutex_unlock(&order.lock);
    free(s);
}
static volatile long counted;
static void count_one(void *user) {
    (void)user;
    hx_atomic_add(&counted, 1);
}
static int pool_test(void) {
    HxPool *pool = hx_pool_new(4, 256);
    CHECK(pool);
    for (int i = 0; i < 200; ++i) {
        Step *s = (Step *)malloc(sizeof *s);
        s->i = i;
        CHECK(hx_pool_run_keyed(pool, 7, record, s) == HX_POOL_TAKEN);
    }
    for (int i = 0; i < 100; ++i)
        while (hx_pool_run(pool, count_one, NULL) != HX_POOL_TAKEN) fake_sleep_ms(1);
    hx_pool_free(pool); /* runs what is queued, then joins */
    CHECK(order.count == 200);
    for (int i = 0; i < 200; ++i) CHECK(order.seen[i] == i);
    CHECK(hx_atomic_load(&counted) == 100);

    HxPool *small = hx_pool_new(1, 1);
    CHECK(small);
    int full = 0;
    for (int i = 0; i < 1000 && !full; ++i) full = hx_pool_run(small, count_one, NULL) == HX_POOL_FULL;
    CHECK(full);
    hx_pool_free(small);
    return 0;
}

/* ── Timers ── */
static int ticks, once;
static void tick_fn(void *user) {
    (void)user;
    ++ticks;
}
static void once_fn(void *user) {
    (void)user;
    ++once;
}
static void never_fn(void *user) {
    (void)user;
    once = 1000;
}
static int timer_test(void) {
    HxTimer *t = hx_timer_every(&host, 1, tick_fn, NULL);
    CHECK(t);
    for (int i = 0; i < 3; ++i) {
        fake_sleep_ms(2);
        fake_tick();
    }
    CHECK(ticks == 3);
    hx_timer_cancel(t);
    fake_sleep_ms(2);
    fake_tick();
    CHECK(ticks == 3);
    CHECK(fake_task_count == 0);

    HxTimer *never = hx_timer_after(&host, 0, never_fn, NULL);
    hx_timer_cancel(never);
    HxTimer *one = hx_timer_after(&host, 0, once_fn, NULL);
    hx_timer_release(one); /* keeps running; the task frees it */
    fake_run_all();
    CHECK(once == 1);
    return 0;
}

/* ── Handles ── */
static int handles_test(void) {
    HxHandleMap m;
    memset(&m, 0, sizeof m);
    int values[100];
    HxCell handles[100];
    for (int i = 0; i < 100; ++i) {
        values[i] = i;
        handles[i] = hx_handles_insert(&m, &values[i]);
        CHECK(handles[i] == i + 1);
    }
    CHECK(hx_handles_remove(&m, 1) == &values[0]);
    CHECK(hx_handles_get(&m, 1) == NULL);
    CHECK(hx_handles_insert(&m, &values[0]) == 101); /* 1 is not given again at once */
    for (int i = 1; i < 100; ++i) CHECK(hx_handles_get(&m, handles[i]) == &values[i]);
    CHECK(hx_handles_count(&m) == 100);
    CHECK(hx_handles_get(&m, 0) == NULL && hx_handles_get(&m, -1) == NULL);
    /* Many removals and inserts: removed slots are reused, the map keeps finding values. */
    for (int round = 0; round < 50; ++round) {
        HxCell h = hx_handles_insert(&m, &values[round]);
        CHECK(hx_handles_remove(&m, h) == &values[round]);
    }
    for (int i = 1; i < 100; ++i) CHECK(hx_handles_get(&m, handles[i]) == &values[i]);
    hx_handles_free(&m);
    return 0;
}

/* ── Throttled and slow ── */
static int log_test(void) {
    for (int i = 0; i < 5; ++i) hx_log_throttled(&host, 1, "db", 40, "db unreachable");
    CHECK(fake_logged("db unreachable") == 1);
    fake_sleep_ms(45);
    hx_log_throttled(&host, 1, "db", 40, "db unreachable");
    CHECK(fake_logged("db unreachable (4 more like it held back)") == 1);

    hx_set_slow_native_us(5000);
    hx_native_done(&host, fake_script, "Fast_Native", hx_now_us());
    uint64_t t = hx_now_us();
    fake_sleep_ms(10);
    hx_native_done(&host, fake_script, "Slow_Native", t);
    CHECK(!fake_logged("Fast_Native"));
    CHECK(fake_logged("native Slow_Native held the script thread for") == 1);
    CHECK(fake_logged("run (work.pwn:3)") == 1);
    return 0;
}

/* ── Config ── */
static int config_test(void) {
    const char *text = "# settings\n"
                       "HOX_C_HOST = db.local   # where\n"
                       "export HOX_C_PORT=3306\n"
                       "HOX_C_GREETING=\"two  spaces\\n\\\"quoted\\\"\"\n"
                       "HOX_C_RAW='a \\n stays'\n"
                       "HOX_C_COLOR=#fff\n"
                       "HOX_C_EMPTY=\n";
    HxConfig c;
    memset(&c, 0, sizeof c);
    CHECK(hx_config_parse(&c, text, strlen(text)));
    CHECK(strcmp(hx_config_get(&c, "HOX_C_HOST"), "db.local") == 0);
    CHECK(strcmp(hx_config_get(&c, "HOX_C_PORT"), "3306") == 0);
    CHECK(strcmp(hx_config_get(&c, "HOX_C_GREETING"), "two  spaces\n\"quoted\"") == 0);
    CHECK(strcmp(hx_config_get(&c, "HOX_C_RAW"), "a \\n stays") == 0);
    CHECK(strcmp(hx_config_get(&c, "HOX_C_COLOR"), "#fff") == 0);
    CHECK(strcmp(hx_config_get(&c, "HOX_C_EMPTY"), "") == 0);
    CHECK(hx_config_get(&c, "HOX_C_MISSING") == NULL);
    hx_config_free(&c);

    const char *wrong[] = {"A=1\nno equals", "1KEY=1", "A=\"open", "A=\"x\" y"};
    const uint32_t lines[] = {2, 1, 1, 1};
    for (int i = 0; i < 4; ++i) {
        memset(&c, 0, sizeof c);
        CHECK(!hx_config_parse(&c, wrong[i], strlen(wrong[i])));
        CHECK(c.error_line == lines[i] && c.error_reason);
        hx_config_free(&c);
    }
    return 0;
}

int main(void) {
    host = fake_host_table();
    int failed = reply_test() || pool_test() || timer_test() || handles_test() || log_test() || config_test();
    if (!failed) puts("work.h: every check passed");
    return failed;
}
