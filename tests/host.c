// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors
//
// A stand-in server for the C and C++ SDK tests: it loads one plugin the way the server
// does, hands it a host table backed by a small fake script, and drives it through every
// export. Built with the sanitizers (HOXORION_SDK_SANITIZE), so a leak, an overflow or a
// data race in the headers fails the test.
//
//   host <plugin.so> <c|cpp>
//
// Every test plugin exports the same natives (tests/c_plugin.c, tests/cpp_plugin.cpp).

#include <hoxorion/plugin.h>

#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

static int failures;
#define CHECK(cond)                                                                    \
    do {                                                                               \
        if (!(cond)) {                                                                 \
            fprintf(stderr, "%s:%d: check failed: %s\n", __FILE__, __LINE__, #cond);   \
            ++failures;                                                                \
        }                                                                              \
    } while (0)

/* ---- The fake script --------------------------------------------------------------- */

#define MEMORY_CELLS 4096
#define MAX_NATIVES 32

struct HxAmx {
    HxCell memory[MEMORY_CELLS];
    const char *native_names[MAX_NATIVES];
    HxNativeFn natives[MAX_NATIVES];
    int native_count;
    HxCell done_sum; /* every value OnDone was called with, added up */
    int done_calls;
};

static struct HxAmx script;
static int reachable = 1; /* 0 once the server is stopping */

static bool in_bounds(HxCell addr, uint64_t count) {
    return addr >= 0 && (uint64_t)addr <= MEMORY_CELLS && count <= (uint64_t)(MEMORY_CELLS - addr);
}

static bool register_native(HxAmx *amx, const char *name, HxNativeFn func) {
    if (amx->native_count == MAX_NATIVES) return false;
    amx->native_names[amx->native_count] = name;
    amx->natives[amx->native_count++] = func;
    return true;
}

static int32_t call_public(HxAmx *amx, const char *name, HxValue *args, uint32_t count, HxCell *result) {
    if (strcmp(name, "OnDone") != 0) return HX_CALL_MISSING;
    if (count != 1 || args[0].kind != HX_VALUE_CELL) return HX_CALL_FAILED;
    amx->done_sum += args[0].cell;
    amx->done_calls++;
    *result = 1;
    return HX_CALL_DONE;
}

/* Host_Add(a, b, &product, out[]): returns a + b, writes a * b and "sum" back. */
static int32_t call_native(HxAmx *amx, const char *name, HxValue *args, uint32_t count, HxCell *result) {
    (void)amx;
    if (strcmp(name, "Host_Add") != 0) return HX_CALL_MISSING;
    if (count != 4 || args[0].kind != HX_VALUE_CELL || args[1].kind != HX_VALUE_CELL ||
        args[2].kind != HX_VALUE_OUT_CELL || args[3].kind != HX_VALUE_OUT_STRING || args[3].len < 4)
        return HX_CALL_FAILED;
    *(HxCell *)args[2].data = args[0].cell * args[1].cell;
    memcpy(args[3].data, "sum", 4);
    *result = args[0].cell + args[1].cell;
    return HX_CALL_DONE;
}

static bool get_cell(HxAmx *amx, HxCell addr, HxCell *out) {
    if (!in_bounds(addr, 1)) return false;
    *out = amx->memory[addr];
    return true;
}

static bool set_cell(HxAmx *amx, HxCell addr, HxCell value) {
    if (!in_bounds(addr, 1)) return false;
    amx->memory[addr] = value;
    return true;
}

/* Unpacked strings: one character per cell, ended by a 0 cell. */
static int64_t get_string(HxAmx *amx, HxCell addr, char *buf, uint32_t cap) {
    if (!in_bounds(addr, 1)) return -1;
    int64_t length = 0;
    while (addr + length < MEMORY_CELLS && amx->memory[addr + length] != 0) ++length;
    if (addr + length == MEMORY_CELLS) return -1;
    if (buf && cap > 0) {
        int64_t copied = length < (int64_t)cap - 1 ? length : (int64_t)cap - 1;
        for (int64_t i = 0; i < copied; ++i) buf[i] = (char)amx->memory[addr + i];
        buf[copied] = '\0';
    }
    return length;
}

static bool set_string(HxAmx *amx, HxCell addr, const char *text, uint32_t max_cells) {
    if (max_cells == 0 || !in_bounds(addr, max_cells)) return false;
    uint32_t i = 0;
    for (; text[i] && i + 1 < max_cells; ++i) amx->memory[addr + i] = (unsigned char)text[i];
    amx->memory[addr + i] = 0;
    return true;
}

static bool get_array(HxAmx *amx, HxCell addr, HxCell *out, uint32_t count) {
    if (!in_bounds(addr, count)) return false;
    memcpy(out, &amx->memory[addr], count * sizeof(HxCell));
    return true;
}

static bool set_array(HxAmx *amx, HxCell addr, const HxCell *values, uint32_t count) {
    if (!in_bounds(addr, count)) return false;
    memcpy(&amx->memory[addr], values, count * sizeof(HxCell));
    return true;
}

static uint32_t cell_bits(HxAmx *amx) {
    (void)amx;
    return 32;
}
static int32_t script_id(HxAmx *amx) { return amx == &script ? 0 : -1; }
static HxAmx *script_at(int32_t id) { return id == 0 && reachable ? &script : NULL; }
static uint32_t script_count(void) { return 1; }

/* ---- Posted tasks, from any thread --------------------------------------------------- */

struct task {
    struct task *next;
    uint64_t due_ms;
    HxPostFn run;
    void *user;
};

static pthread_mutex_t queue_lock = PTHREAD_MUTEX_INITIALIZER;
static struct task *queue;
static int closed;

static uint64_t now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (uint64_t)t.tv_sec * 1000u + (uint64_t)t.tv_nsec / 1000000u;
}

static bool post_after(uint32_t delay_ms, HxPostFn run, void *user) {
    if (!run) return false;
    struct task *t = malloc(sizeof *t);
    if (!t) return false;
    t->due_ms = now_ms() + delay_ms;
    t->run = run;
    t->user = user;
    pthread_mutex_lock(&queue_lock);
    if (closed) {
        pthread_mutex_unlock(&queue_lock);
        free(t);
        return false;
    }
    t->next = queue;
    queue = t;
    pthread_mutex_unlock(&queue_lock);
    return true;
}

static bool post(HxPostFn run, void *user) { return post_after(0, run, user); }

/* Runs every task that is due (all of them when `all`), outside the lock. */
static void run_due(int all) {
    for (;;) {
        pthread_mutex_lock(&queue_lock);
        struct task **link = &queue, *found = NULL;
        uint64_t now = now_ms();
        for (; *link; link = &(*link)->next)
            if (all || (*link)->due_ms <= now) {
                found = *link;
                *link = found->next;
                break;
            }
        pthread_mutex_unlock(&queue_lock);
        if (!found) return;
        found->run(found->user);
        free(found);
    }
}

/* ---- The log ------------------------------------------------------------------------- */

static pthread_mutex_t log_lock = PTHREAD_MUTEX_INITIALIZER;
static int log_lines;
static char last_line[256];

static void host_log(uint32_t plugin, uint32_t level, const char *text) {
    pthread_mutex_lock(&log_lock);
    ++log_lines;
    snprintf(last_line, sizeof last_line, "%s", text);
    pthread_mutex_unlock(&log_lock);
    fprintf(stderr, "[plugin %u, level %u] %s\n", plugin, level, text);
}

/* Where the script called the running native: fixed text, as a script built with -d3 gives. */
static int64_t caller(HxAmx *amx, char *buf, uint32_t cap) {
    (void)amx;
    static const char text[] = "in native Test_X, called at t.pwn:3";
    if (buf && cap) snprintf(buf, cap, "%s", text);
    return (int64_t)(sizeof text - 1);
}

/* Debug hooks the plugin added: run by step(), as the server runs them at each line. */
static struct { HxDebugHookFn hook; void *user; } hooks[4];
static int hook_count;

static bool add_debug_hook(HxAmx *amx, HxDebugHookFn hook, void *user) {
    (void)amx;
    for (int i = 0; i < hook_count; ++i)
        if (hooks[i].hook == hook && hooks[i].user == user) return true;
    if (hook_count == 4) return false;
    hooks[hook_count].hook = hook;
    hooks[hook_count].user = user;
    ++hook_count;
    return true;
}

static bool remove_debug_hook(HxAmx *amx, HxDebugHookFn hook, void *user) {
    (void)amx;
    for (int i = 0; i < hook_count; ++i)
        if (hooks[i].hook == hook && hooks[i].user == user) {
            hooks[i] = hooks[--hook_count];
            return true;
        }
    return false;
}

/* Every code offset is "main (t.pwn:5)" in this script. */
static int64_t locate(HxAmx *amx, HxCell address, char *buf, uint32_t cap) {
    (void)amx;
    (void)address;
    static const char text[] = "main (t.pwn:5)";
    if (buf && cap) snprintf(buf, cap, "%s", text);
    return (int64_t)(sizeof text - 1);
}

/* One line of the script: every hook is called; false when one stopped it. */
static bool step(HxAmx *amx, HxCell pri) {
    HxRegisters at = {8, 0, 0, 0, pri, 0};
    bool go_on = true;
    for (int i = 0; i < hook_count; ++i) go_on = hooks[i].hook(amx, &at, hooks[i].user) && go_on;
    return go_on;
}

/* ---- Driving the plugin -------------------------------------------------------------- */

static HxNativeFn native(const char *name) {
    for (int i = 0; i < script.native_count; ++i)
        if (strcmp(script.native_names[i], name) == 0) return script.natives[i];
    return NULL;
}

/* Calls native `name` with `count` arguments; a missing native is a failed check. */
static HxCell call(const char *name, int count, const HxCell *args) {
    HxNativeFn f = native(name);
    CHECK(f != NULL);
    if (!f) return 0;
    HxCell params[8] = {count};
    for (int i = 0; i < count; ++i) params[i + 1] = args[i];
    return f(&script, params);
}

static void put_string(HxCell addr, const char *text) {
    size_t i = 0;
    for (; text[i]; ++i) script.memory[addr + i] = (unsigned char)text[i];
    script.memory[addr + i] = 0;
}

static int string_is(HxCell addr, const char *text) {
    char got[MEMORY_CELLS];
    return get_string(&script, addr, got, sizeof got) >= 0 && strcmp(got, text) == 0;
}

/* Ticks the plugin and runs due tasks until OnDone was called `calls` times. */
static void tick_until(void (*tick)(void), int calls) {
    uint64_t give_up = now_ms() + 5000;
    while (script.done_calls < calls && now_ms() < give_up) {
        if (tick) tick();
        run_due(0);
        struct timespec pause = {0, 1000000};
        nanosleep(&pause, NULL);
    }
}

/* dlsym returns an object pointer; ISO C has no cast from it to a function pointer, so
 * the bits are copied instead, as POSIX allows. */
#define SYMBOL(ret, name, params)                                  \
    ret(*name) params = NULL;                                      \
    do {                                                           \
        void *address = dlsym(plugin, "hoxorion_plugin_" #name);   \
        memcpy(&name, &address, sizeof address);                   \
    } while (0)

int main(int argc, char **argv) {
    if (argc != 3) {
        fprintf(stderr, "usage: host <plugin> <c|cpp>\n");
        return 2;
    }
    int cpp = strcmp(argv[2], "cpp") == 0;
    void *plugin = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    if (!plugin) {
        fprintf(stderr, "%s\n", dlerror());
        return 2;
    }

    SYMBOL(uint32_t, abi_version, (void));
    SYMBOL(bool, load, (const HxHostApi *));
    SYMBOL(void, unload, (void));
    SYMBOL(void, amx_load, (HxAmx *));
    SYMBOL(void, amx_unload, (HxAmx *));
    SYMBOL(void, tick, (void));
    SYMBOL(void, player_connect, (int32_t));
    SYMBOL(void, player_disconnect, (int32_t, int32_t));
    SYMBOL(void, event, (const char *, const HxValue *, uint32_t));
    CHECK(abi_version && load && unload && amx_load && amx_unload && tick && player_connect &&
          player_disconnect && event);
    if (failures) return 1;
    CHECK(abi_version() == HX_ABI_VERSION);

    HxHostApi host = {
        HX_ABI_VERSION, (uint32_t)sizeof(HxHostApi), register_native, call_public, call_native,
        get_cell, set_cell, get_string, set_string, get_array, set_array, cell_bits, script_id,
        script_at, script_count, post, host_log, post_after, 7, caller, add_debug_hook,
        remove_debug_hook, locate,
    };

    /* A table smaller than the plugin was built against is refused, and so is none. */
    HxHostApi short_table = host;
    short_table.size = (uint32_t)offsetof(HxHostApi, post_after);
    CHECK(!HX_HAS(&short_table, post_after));
    CHECK(HX_HAS(&host, plugin));
    CHECK(!load(NULL));
    CHECK(!load(&short_table));
    if (cpp) unload(); /* nothing was made; unloading must still be harmless */

    CHECK(load(&host));
    CHECK(log_lines > 0);
    amx_load(&script);

    /* Strings, both ways: a short one and one longer than the C++ first read. */
    put_string(100, "World");
    CHECK(call("Test_Greet", 3, (HxCell[]){100, 200, 32}) == 5);
    CHECK(string_is(200, "Hello, World!"));
    char long_name[600];
    memset(long_name, 'x', sizeof long_name - 1);
    long_name[sizeof long_name - 1] = '\0';
    put_string(1000, long_name);
    CHECK(call("Test_Greet", 3, (HxCell[]){1000, 2000, 1024}) == (HxCell)strlen(long_name));
    /* A buffer too small truncates, never overruns. */
    script.memory[310] = 77;
    CHECK(call("Test_Greet", 3, (HxCell[]){100, 300, 10}) == 5);
    CHECK(string_is(300, "Hello, Wo"));
    CHECK(script.memory[310] == 77);
    /* An address outside the script fails cleanly. */
    CHECK(call("Test_Greet", 3, (HxCell[]){MEMORY_CELLS + 5, 300, 10}) == 0);
    /* Too few arguments. */
    CHECK(call("Test_Greet", 1, (HxCell[]){100}) == 0);

    /* Arrays and references. */
    for (int i = 0; i < 5; ++i) script.memory[400 + i] = i + 1;
    CHECK(call("Test_Sum", 2, (HxCell[]){400, 5}) == 15);
    CHECK(script.memory[400] == 2 && script.memory[404] == 10); /* doubled in place */
    script.memory[500] = 21;
    CHECK(call("Test_Double", 1, (HxCell[]){500}) == 1);
    CHECK(script.memory[500] == 42);
    script.memory[501] = (HxCell)(int32_t)0x40200000; /* 2.5f */
    CHECK(call("Test_Half", 1, (HxCell[]){501}) == 1);
    CHECK(hx_cell_to_float(script.memory[501], 32) == 1.25);

    /* Calls back into the host. */
    CHECK(call("Test_CallHost", 2, (HxCell[]){6, 7}) == 13 + 42);

    /* Events: integers and text. */
    HxValue args[2] = {hx_cell(3), hx_string("hello")};
    event("OnPlayerText", args, 2);
    event("OnSomething", NULL, 0);
    CHECK(call("Test_Events", 0, NULL) == 2 * 1000 + 3 + 5);

    player_connect(4);
    player_disconnect(4, HX_LEAVE_QUIT);
    CHECK(call("Test_Players", 0, NULL) == 4 * 10 + HX_LEAVE_QUIT);

    /* Posted work: now, later, and from another thread — 2v + 3v + 5v. */
    CHECK(call("Test_Post", 1, (HxCell[]){4}) == 1);
    tick_until(tick, 3);
    CHECK(script.done_calls == 3);
    CHECK(script.done_sum == 40);

    if (cpp) {
        bool (*filter)(const char *, const HxValue *, uint32_t) =
            (bool (*)(const char *, const HxValue *, uint32_t))dlsym(plugin, "hoxorion_plugin_filter");
        CHECK(filter != NULL);
        if (filter) {
            HxValue yes[2] = {hx_cell(1), hx_string("yes")}, no[2] = {hx_cell(1), hx_string("no")};
            CHECK(filter("OnPlayerText", yes, 2));
            CHECK(!filter("OnPlayerText", no, 2));
            CHECK(filter("OnPlayerCommandText", no, 2));
        }
        int before = log_lines;
        CHECK(call("Test_Throw", 0, NULL) == 0);
        CHECK(log_lines == before + 1);
        CHECK(strstr(last_line, "threw") != NULL);
        CHECK(call("Test_PostThrow", 0, NULL) == 1);
        tick_until(tick, 4);
        CHECK(script.done_calls == 4);
        CHECK(strstr(last_line, "threw") != NULL);
    }

    /* A missing argument is logged with where the script called the native. */
    {
        int before = log_lines;
        CHECK(call("Test_Divide", 1, (HxCell[]){6}) == 0);
        CHECK(log_lines == before + 1);
        CHECK(strstr(last_line, "argument 2 is missing") != NULL);
        CHECK(strstr(last_line, "t.pwn:3") != NULL);
        CHECK(call("Test_Divide", 2, (HxCell[]){42, 6}) == 7);
        if (cpp) { /* a typed native's error is logged and returns 0 */
            before = log_lines;
            CHECK(call("Test_Divide", 2, (HxCell[]){1, 0}) == 0);
            CHECK(log_lines == before + 1);
            CHECK(strstr(last_line, "division by zero") != NULL);
        }
    }

    /* Log files rotate: path, path.1, path.2, never more than keep. */
    {
        char dir[] = "/tmp/hxlogXXXXXX", path[600], name[620];
        CHECK(mkdtemp(dir) != NULL);
        snprintf(path, sizeof path, "%s/plugin.log", dir);
        put_string(3000, path);
        CHECK(call("Test_LogFile", 1, (HxCell[]){3000}) == 1);
        FILE *f = fopen(path, "r");
        CHECK(f != NULL);
        if (f) fclose(f);
        for (int n = 1; n <= 3; ++n) {
            snprintf(name, sizeof name, "%s.%d", path, n);
            f = fopen(name, "r");
            CHECK((f != NULL) == (n <= 2));
            if (f) fclose(f);
            remove(name);
        }
        remove(path);
        rmdir(dir);
    }

    /* Stopping: work still queued runs before unload, with no script reachable, and work
     * posted after that is refused — either way its memory is given back. */
    if (cpp) { /* a debug hook: sees each line, can stop the script, is gone once removed */
        CHECK(call("Test_Trace", 0, NULL) == 1);
        CHECK(step(&script, 0));
        CHECK(!step(&script, 99));
        CHECK(call("Test_TraceStop", 0, NULL) == 2);
        CHECK(hook_count == 0);
        CHECK(step(&script, 99));
    }

    CHECK(call("Test_Post", 1, (HxCell[]){1}) == 1);
    amx_unload(&script);
    reachable = 0;
    pthread_mutex_lock(&queue_lock);
    closed = 1;
    pthread_mutex_unlock(&queue_lock);
    run_due(1);
    unload();
    run_due(1);
    CHECK(queue == NULL);

    dlclose(plugin);
    if (failures) fprintf(stderr, "%d check(s) failed\n", failures);
    return failures ? 1 : 0;
}
