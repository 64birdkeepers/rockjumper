// The edge coverage a fuzzer reads from a `fuzzilli` build, in C so the instrumentation skips it.
// An edge's first run sets its guard's bit in the bitmap `SHM_ID` names, then zeroes the guard.

#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

// The bitmap's size, a count of edges in front, as the fuzzer lays it out.
#define SHM_SIZE 0x200000
#define MAX_EDGES ((SHM_SIZE - 4) * 8)

struct shared {
    uint32_t edges;
    unsigned char bits[];
};

static struct shared *bitmap;
static uint32_t *guards_start, *guards_stop;

// Numbers every guard again, so the next program's edges are each counted once more.
void __sanitizer_cov_reset_edgeguards(void) {
    uint64_t n = 0;
    for (uint32_t *guard = guards_start; guard < guards_stop && n < MAX_EDGES; guard++) {
        *guard = ++n;
    }
}

void __sanitizer_cov_trace_pc_guard_init(uint32_t *start, uint32_t *stop) {
    // Every module's constructor names the one section of guards, only the first takes it. The
    // section is known by its bounds, an edge run in between having zeroed its guard.
    if (start == stop || (start == guards_start && stop == guards_stop)) {
        return;
    }
    if (guards_start) {
        fprintf(stderr, "coverage: guards in more than one section\n");
        _exit(-1);
    }
    guards_start = start;
    guards_stop = stop;
    const char *name = getenv("SHM_ID");
    if (!name) {
        bitmap = malloc(SHM_SIZE);
    } else {
        int fd = shm_open(name, O_RDWR, S_IRUSR | S_IWUSR);
        if (fd < 0) {
            fprintf(stderr, "coverage: the shared bitmap will not open: %s\n", strerror(errno));
            _exit(-1);
        }
        bitmap = mmap(0, SHM_SIZE, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        if (bitmap == MAP_FAILED) {
            fprintf(stderr, "coverage: the shared bitmap will not map\n");
            _exit(-1);
        }
    }
    __sanitizer_cov_reset_edgeguards();
    bitmap->edges = (uint32_t)(stop - start);
}

void __sanitizer_cov_trace_pc_guard(uint32_t *guard) {
    uint32_t index = *guard;
    // An edge run before the bitmap is there, or already counted this program.
    if (!index) {
        return;
    }
    bitmap->bits[index / 8] |= 1 << (index % 8);
    *guard = 0;
}
