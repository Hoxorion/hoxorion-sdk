// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors
//
// A plugin's own log file, beside the server's log, rotated by size — the same behaviour
// as the Rust SDK's `log::to_file`.
//
//     static HxLogFile file;
//     hx_log_file_open(&file, "logs/plugins/mine.log", 10u << 20, 5);
//     hx_log_to(host, &file, 2, "a line");   // to the server's log AND the file
//
// Past `rotate_at` bytes the file becomes `mine.log.1`, the `.1` before it `.2`, and so on;
// the oldest past `keep` is deleted (`keep` 0 starts the file over). Lines carry the time in
// UTC. A write that fails closes the file, says so once in the server's log, and the
// server's log keeps every line.
//
// The directory must exist. An HxLogFile is used by one thread at a time: guard it yourself
// to log from several (plugin.hpp's hoxorion::log::to_file does that for C++).

#ifndef HOXORION_LOG_FILE_H
#define HOXORION_LOG_FILE_H

#include <hoxorion/plugin.h>

#include <stdio.h>
#include <time.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct HxLogFile {
    char path[512];
    uint64_t rotate_at;
    uint32_t keep;
    uint32_t level; /* lines above it (0 error .. 3 debug) are dropped; set by open to 3 */
    FILE *file;     /* NULL: not writing */
    uint64_t size;
} HxLogFile;

/* Opens (appending) `path`. False if it cannot be opened or the path is too long. */
static inline bool hx_log_file_open(HxLogFile *f, const char *path, uint64_t rotate_at,
                                    uint32_t keep) {
    size_t len = strlen(path);
    if (len >= sizeof f->path - 12) return false; /* room for ".NNNNNNNNNN" */
    memcpy(f->path, path, len + 1);
    f->rotate_at = rotate_at < 4096 ? 4096 : rotate_at;
    f->keep = keep;
    f->level = 3;
    f->file = fopen(path, "ab");
    if (!f->file) return false;
    fseek(f->file, 0, SEEK_END);
    long at = ftell(f->file);
    f->size = at > 0 ? (uint64_t)at : 0;
    return true;
}

static inline void hx_log_file_close(HxLogFile *f) {
    if (f->file) fclose(f->file);
    f->file = NULL;
}

/* `path` followed by ".n". */
static inline void hx_log_file_numbered(const HxLogFile *f, uint32_t n, char *out, size_t cap) {
    snprintf(out, cap, "%s.%u", f->path, n);
}

static inline bool hx_log_file_rotate(HxLogFile *f) {
    fclose(f->file);
    f->file = NULL;
    if (f->keep > 0) {
        char from[sizeof f->path], to[sizeof f->path];
        hx_log_file_numbered(f, f->keep, to, sizeof to);
        remove(to);
        for (uint32_t n = f->keep; n-- > 1;) { /* keep-1 down to 1 */
            hx_log_file_numbered(f, n, from, sizeof from);
            hx_log_file_numbered(f, n + 1, to, sizeof to);
            rename(from, to); /* a missing one fails, which is fine */
        }
        hx_log_file_numbered(f, 1, to, sizeof to);
        if (rename(f->path, to) != 0) return false;
        f->file = fopen(f->path, "ab");
    } else {
        f->file = fopen(f->path, "wb");
    }
    f->size = 0;
    return f->file != NULL;
}

/* `now` as YYYY-MM-DD HH:MM:SS in UTC, into 20 bytes. */
static inline void hx_log_file_utc(time_t now, char out[20]) {
    int64_t secs = (int64_t)now;
    int64_t days = secs / 86400, rest = secs % 86400;
    if (rest < 0) {
        rest += 86400;
        days -= 1;
    }
    int64_t z = days + 719468;
    int64_t era = (z >= 0 ? z : z - 146096) / 146097;
    int64_t doe = z - era * 146097;
    int64_t yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    int64_t doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    int64_t mp = (5 * doy + 2) / 153;
    int64_t day = doy - (153 * mp + 2) / 5 + 1;
    int64_t month = mp < 10 ? mp + 3 : mp - 9;
    int64_t year = yoe + era * 400 + (month <= 2);
    snprintf(out, 20, "%04d-%02d-%02d %02d:%02d:%02d", (int)year, (int)month, (int)day,
             (int)(rest / 3600), (int)(rest / 60 % 60), (int)(rest % 60));
}

/* One line into the file, rotating first when it would not fit. False when writing failed
 * (the file is closed then). */
static inline bool hx_log_file_write(HxLogFile *f, uint32_t level, const char *text) {
    static const char *const names[] = {"ERROR", "WARN", "INFO", "DEBUG"};
    if (!f->file) return true;
    char stamp[20];
    hx_log_file_utc(time(NULL), stamp);
    const char *name = names[level > 3 ? 3 : level];
    uint64_t line = 1 + 19 + 3 + strlen(name) + 2 + strlen(text) + 1;
    if (f->size > 0 && f->size + line > f->rotate_at && !hx_log_file_rotate(f)) {
        hx_log_file_close(f);
        return false;
    }
    int n = fprintf(f->file, "[%s] [%s] %s\n", stamp, name, text);
    if (n < 0 || fflush(f->file) != 0) {
        hx_log_file_close(f);
        return false;
    }
    f->size += (uint64_t)n;
    return true;
}

/* A line to the server's log and, when `f` is open, to the file — if `level` is within the
 * file's `level`. A failed write is reported once, in the server's log. */
static inline void hx_log_to(const HxHostApi *host, HxLogFile *f, uint32_t level,
                             const char *text) {
    if (f && level > f->level) return;
    if (f && f->file && !hx_log_file_write(f, level, text))
        hx_log(host, 0, "the plugin's log file stopped being written");
    hx_log(host, level, text);
}

#ifdef __cplusplus
}
#endif

#endif /* HOXORION_LOG_FILE_H */
