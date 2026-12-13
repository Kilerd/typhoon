/* A C constructor that must NOT run when its extern block is never called. */
#include <stdio.h>

__attribute__((constructor))
static void should_not_run(void) {
    fputs("constructor ran\n", stdout);
    fflush(stdout);
}

int unused_c_fn(void) {
    return 1;
}
