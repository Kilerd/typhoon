/* checksum.c from RFC-0007 3.2. */
#include <stdint.h>

int64_t fnv1a(const char *s) {
    uint64_t h = 14695981039346656037ULL;
    for (; *s != '\0'; s++) {
        h ^= (unsigned char)*s;
        h *= 1099511628211ULL;
    }
    return (int64_t)h;
}

double mean3(double a, double b, double c) {
    return (a + b + c) / 3.0;
}
