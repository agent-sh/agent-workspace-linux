// Move wall time inside the test process while leaving monotonic time alone.
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdlib.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

int clock_gettime(clockid_t clock, struct timespec *value) {
    int result = syscall(SYS_clock_gettime, clock, value);
    const char *path = getenv("AWL_TEST_REALTIME_OFFSET");
    if (result == 0 && clock == CLOCK_REALTIME && path != NULL) {
        int fd = open(path, O_RDONLY | O_CLOEXEC);
        if (fd >= 0) {
            char text[32] = {0};
            if (read(fd, text, sizeof(text) - 1) > 0)
                value->tv_sec += strtol(text, NULL, 10);
            close(fd);
        }
    }
    return result;
}
