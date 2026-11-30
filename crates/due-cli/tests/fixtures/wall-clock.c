// Advance realtime in the test process tree when the driver creates a marker.
// Monotonic clocks keep their normal rate during provider cleanup.
#define _GNU_SOURCE
#include <errno.h>
#include <stdlib.h>
#include <time.h>
#include <unistd.h>

#ifdef __APPLE__
static int fixture_clock_gettime(clockid_t clock, struct timespec *time) {
    int status = clock_gettime(clock, time);
#else
#include <sys/syscall.h>
int clock_gettime(clockid_t clock, struct timespec *time) {
    int status = syscall(SYS_clock_gettime, clock, time);
#endif
    if (status == 0 && clock == CLOCK_REALTIME) {
        int saved_errno = errno;
        const char *marker = getenv("DUE_TEST_WALL_JUMP");
        if (marker && access(marker, F_OK) == 0) {
            time->tv_sec += 3600;
        }
        errno = saved_errno;
    }
    return status;
}

#ifdef __APPLE__
__attribute__((used, section("__DATA,__interpose")))
static const struct {
    int (*replacement)(clockid_t, struct timespec *);
    int (*original)(clockid_t, struct timespec *);
} realtime_clock = {fixture_clock_gettime, clock_gettime};
#endif
