// Gives one test process a wrong clock and a full disk, without touching the computer's own.
//
//     cc -shared -fPIC -O2 -o shim.so shim.c -ldl
//     LD_PRELOAD=shim.so NACRE_SHIM=<folder> program
//
// The folder may hold `clock` (seconds to add to the time of day, for everyone and at once) and
// `clock-own` (the same, for this process only), and `full` (writing fails with "no space left";
// with 2 in it, only for the files of the search).
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <sys/types.h>
#include <sys/uio.h>
#include <time.h>
#include <unistd.h>

#define REAL(name) ({ static __typeof__(&name) f; if (!f) f = dlsym(RTLD_NEXT, #name); f; })

static volatile long skew;
static volatile int full;
static volatile long looked = -1;
static __thread int inside;

static long number(const char *dir, const char *name) {
    char path[512], text[32] = {0};
    snprintf(path, sizeof path, "%s/%s", dir, name);
    int file = REAL(open)(path, O_RDONLY | O_CLOEXEC);
    if (file < 0) return 0;
    ssize_t got = REAL(read)(file, text, sizeof text - 1);
    REAL(close)(file);
    return got > 0 ? atol(text) : 0;
}

static void look(void) {
    if (inside) return;
    struct timespec now;
    REAL(clock_gettime)(CLOCK_MONOTONIC, &now);
    long tick = now.tv_sec * 10 + now.tv_nsec / 100000000;
    if (tick == looked) return;
    inside = 1;
    looked = tick;
    const char *dir = getenv("NACRE_SHIM");
    if (dir) {
        const char *own = getenv("NACRE_SHIM_OWN");
        long sum = number(dir, "clock");
        full = 0;
        if (own) {
            sum += number(own, "clock-own");
            full = number(own, "full");
        }
        skew = sum;
    }
    inside = 0;
}

int clock_gettime(clockid_t clock, struct timespec *to) {
    int result = REAL(clock_gettime)(clock, to);
    if (clock == CLOCK_REALTIME || clock == CLOCK_REALTIME_COARSE) { look(); to->tv_sec += skew; }
    return result;
}
int gettimeofday(struct timeval *restrict to, void *restrict zone) {
    int result = REAL(gettimeofday)(to, zone);
    look();
    to->tv_sec += skew;
    return result;
}
time_t time(time_t *to) {
    struct timespec now;
    clock_gettime(CLOCK_REALTIME, &now);
    if (to) *to = now.tv_sec;
    return now.tv_sec;
}

// Only files on disk: sockets, pipes and the log go on.
static int refuse(int file) {
    look();
    struct stat what;
    if (!full || file <= 2 || fstat(file, &what) || !S_ISREG(what.st_mode)) return 0;
    if (full == 2) {
        char link[64], path[1024];
        snprintf(link, sizeof link, "/proc/self/fd/%d", file);
        ssize_t length = readlink(link, path, sizeof path - 1);
        if (length < 0) return 0;
        path[length] = 0;
        if (!strstr(path, "/search/")) return 0;
    }
    errno = ENOSPC;
    return 1;
}
ssize_t write(int file, const void *data, size_t size) { return refuse(file) ? -1 : REAL(write)(file, data, size); }
ssize_t pwrite(int file, const void *data, size_t size, off_t at) { return refuse(file) ? -1 : REAL(pwrite)(file, data, size, at); }
ssize_t pwrite64(int file, const void *data, size_t size, off64_t at) { return refuse(file) ? -1 : REAL(pwrite64)(file, data, size, at); }
ssize_t writev(int file, const struct iovec *parts, int count) { return refuse(file) ? -1 : REAL(writev)(file, parts, count); }
int fallocate(int file, int mode, off_t at, off_t size) { return refuse(file) ? -1 : REAL(fallocate)(file, mode, at, size); }
