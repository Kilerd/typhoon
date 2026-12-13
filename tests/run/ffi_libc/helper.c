/* Portable C helpers for tests/run/ffi_libc. */
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

const char *ffi_null_str(void) {
    return NULL;
}

const char *ffi_non_utf8(void) {
    static const unsigned char raw[] = { 'o', 'k', '-', 0xFF, '!', 0 };
    return (const char *)raw;
}

bool ffi_negate_bool(bool b) {
    return !b;
}

int ffi_echo_cint(int x) {
    return x;
}

int64_t ffi_nullable_str_len(const char *s) {
    if (s == NULL) {
        return -1;
    }
    int64_t n = 0;
    while (s[n] != '\0') {
        n++;
    }
    return n;
}
