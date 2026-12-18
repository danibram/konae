#define _GNU_SOURCE
#include <assert.h>
#include <fcntl.h>
#include <poll.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifdef NDEBUG
#error Assertions must be enabled for this benchmark
#endif

static int request[2], reply[2];
static unsigned char data[4096];
enum { COMMAND = 360, ACTION = 180, ROWS = 2752, RESULT = 2816 };
enum { LOCAL, SAME_CPU, SEPARATE_CPUS, FREE };

static long ns(clockid_t id) {
    struct timespec t;
    assert(clock_gettime(id, &t) == 0);
    return t.tv_sec * 1000000000L + t.tv_nsec;
}

static void send_frame(int fd, int size) {
    assert(write(fd, data, size) == size);
}

static void receive_frame(int fd, int size) {
    struct pollfd p = {fd, POLLIN, 0};
    assert(poll(&p, 1, 1000) == 1 && (p.revents & POLLIN));
    assert(read(fd, data, sizeof(data)) == size);
}

static void affinity(int cpu) {
    cpu_set_t mask;
    CPU_ZERO(&mask);
    CPU_SET(cpu, &mask);
    assert(sched_setaffinity(0, sizeof(mask), &mask) == 0);
}

static void action(void) {
    receive_frame(request[0], COMMAND);
    send_frame(reply[1], ACTION);
}

static void finish(void) {
    receive_frame(request[0], ROWS);
    send_frame(reply[1], RESULT);
}

static void cycle(int local) {
    send_frame(request[1], COMMAND);
    if (local) action();
    receive_frame(reply[0], ACTION);
    send_frame(request[1], ROWS);
    if (local) finish();
    receive_frame(reply[0], RESULT);
}

int main(int argc, char **argv) {
    assert(argc == 4);
    int mode = atoi(argv[1]), n = atoi(argv[2]), round = atoi(argv[3]);
    assert(mode >= LOCAL && mode <= FREE && n > 0 && round >= 0);
    assert(pipe2(request, O_NONBLOCK) == 0 && pipe2(reply, O_NONBLOCK) == 0);
    struct { long cpu, switches; } child = {0};
    int metrics[2];
    assert(pipe(metrics) == 0);
    pid_t pid = 0;
    int cpu = round % 6;
    if (mode != LOCAL) {
        pid = fork();
        assert(pid >= 0);
        if (!pid) {
            if (mode != FREE) affinity(mode == SAME_CPU ? cpu : (cpu + 1) % 6);
            for (int i = 0; i < 500; i++) {
                action();
                finish();
            }
            struct rusage a, b;
            assert(getrusage(RUSAGE_SELF, &a) == 0);
            long start = ns(CLOCK_PROCESS_CPUTIME_ID);
            for (int i = 0; i < n; i++) {
                action();
                finish();
            }
            child.cpu = ns(CLOCK_PROCESS_CPUTIME_ID) - start;
            assert(getrusage(RUSAGE_SELF, &b) == 0);
            child.switches = b.ru_nvcsw - a.ru_nvcsw;
            assert(write(metrics[1], &child, sizeof(child)) == sizeof(child));
            _exit(0);
        }
    }
    if (mode != FREE) affinity(cpu);
    for (int i = 0; i < 500; i++) cycle(mode == LOCAL);
    struct rusage a, b;
    long t0 = ns(CLOCK_MONOTONIC), c0 = ns(CLOCK_PROCESS_CPUTIME_ID);
    assert(getrusage(RUSAGE_SELF, &a) == 0);
    for (int i = 0; i < n; i++) cycle(mode == LOCAL);
    assert(getrusage(RUSAGE_SELF, &b) == 0);
    long elapsed = ns(CLOCK_MONOTONIC) - t0, own = ns(CLOCK_PROCESS_CPUTIME_ID) - c0;
    if (pid) {
        int status = 0;
        assert(waitpid(pid, &status, 0) == pid && status == 0);
        assert(read(metrics[0], &child, sizeof(child)) == sizeof(child));
    }
    printf("%d\t%d\t%d\t%.4f\t%.4f\t%.4f\t%.4f\t%.4f\n", round, mode, n,
           elapsed / (1000. * n), own / (1000. * n), child.cpu / (1000. * n),
           (b.ru_nvcsw - a.ru_nvcsw) / (double)n, child.switches / (double)n);
}
