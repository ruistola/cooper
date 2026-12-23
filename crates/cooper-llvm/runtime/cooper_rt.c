/*
 * The Cooper runtime, linked into every program.
 *
 * It owns the process entry point: the C `main` runs any runtime setup and then the
 * program's own `main`, which the compiler exports as `cooper_main` returning the
 * process exit status. It also implements the operations generated code calls into.
 */

#include "cooper.h"
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

/* The exit status of a program stopped by a runtime error. */
#define PANIC_STATUS 101

extern int cooper_main(void);

int main(void) {
    cooper_gc_init();
    cooper_run_main(cooper_main);
}

/* Which test a test program runs: the number in the environment variable COOPER_TEST,
   or -1 when it is not set. */
int32_t cooper_test_index(void) {
    const char *which = getenv("COOPER_TEST");
    return which ? (int32_t)atoi(which) : -1;
}

/* Stop the program on a runtime error (overflow, division by zero, ...). `message`
   names the error and its source location. */
_Noreturn void cooper_panic(const char *message) {
    fflush(stdout);
    fprintf(stderr, "panic: %s\n", message);
    exit(PANIC_STATUS);
}

/* Stop the program with a runtime error, for the standard library's own checks (generated code
   declares cooper_panic itself, as noreturn). */
void cooper_fail(const char *message) {
    cooper_panic(message);
}

void *cooper_local_alloc(size_t size, const CooperType *type) {
    void *storage = cooper_local_take(size);
    return storage ? storage : cooper_alloc(size, type);
}

/* The runtime functions that allocate for the program take `local`: nonzero to allocate on the local stack, which
   the compiler asks for when it shows the storage does not outlive the caller's frame or region. */
static void *alloc_in(size_t size, const CooperType *type, int32_t local) {
    return local ? cooper_local_alloc(size, type) : cooper_alloc(size, type);
}

/* A string as generated code lays it out: its bytes and their count. */
typedef struct {
    const char *data;
    uint64_t len;
} CooperString;

/* Concatenate two strings into a fresh one, written to `out`. */
void cooper_string_concat(const char *a, uint64_t a_len, const char *b, uint64_t b_len,
                          CooperString *out, int32_t local) {
    uint64_t len = a_len + b_len;
    if (len < a_len) {
        cooper_panic("string too long");
    }
    char *data = alloc_in(len, NULL, local);
    if (a_len) memcpy(data, a, a_len);
    if (b_len) memcpy(data + a_len, b, b_len);
    out->data = data;
    out->len = len;
}

/* Whether two strings hold the same bytes: 1 if so, 0 if not. */
int32_t cooper_string_eq(const char *a, uint64_t a_len, const char *b, uint64_t b_len) {
    return a_len == b_len && (a_len == 0 || memcmp(a, b, a_len) == 0);
}

/* Fresh element storage of `capacity` elements of `size` bytes, holding a copy of the
   `len` elements at `data`. Storage with spare capacity ends in its ownership word: at the
   elements' size rounded up to 8 bytes, the address of the slot after the last element any
   copy of the array has pushed. A push writes into spare capacity only when that slot is
   right after its own last element, so copies sharing the storage never write the same slot;
   the generated push and reserve read and advance the word. The write barrier for storing the
   result over an array's pointer to `data` is applied here, which keeps it out of the generated
   push and reserve. */
void *cooper_array_grow(const void *data, uint64_t len, uint64_t capacity, uint64_t size,
                        const CooperType *elem, int32_t local) {
    if (size && capacity > (UINT64_MAX - 15) / size) {
        cooper_panic("array too large");
    }
    char *grown;
    if (capacity == len) {
        grown = alloc_in(capacity * size, elem, local);
    } else {
        uint64_t word = (capacity * size + 7) & ~(uint64_t)7;
        grown = local ? cooper_local_take(word + 8) : NULL;
        if (!grown) grown = cooper_alloc_with_word(word, elem);
        *(char **)(grown + word) = grown + len * size;
    }
    cooper_typed_copy(grown, data, len * size, elem);
    if (__atomic_load_n(&cooper_barrier_on, __ATOMIC_RELAXED)) {
        cooper_barrier_pointer((void *)data, grown);
    }
    return grown;
}

/* A NUL-terminated copy of a string's bytes, for C. */
char *cooper_to_cstring(const char *data, uint64_t len) {
    if (len == UINT64_MAX) {
        cooper_panic("string too long");
    }
    char *c = cooper_alloc(len + 1, NULL);
    if (len) memcpy(c, data, len);
    return c;
}

/* The length of the valid UTF-8 sequence at `p`, with `left` bytes remaining, or 0 if the
   bytes there are not one: overlong forms, surrogates, and values past U+10FFFF included. */
static uint32_t utf8_valid(const unsigned char *p, uint64_t left) {
    uint32_t c = p[0];
    if (c < 0x80) return 1;
    uint32_t need = (c & 0xE0) == 0xC0 ? 2 : (c & 0xF0) == 0xE0 ? 3 : (c & 0xF8) == 0xF0 ? 4 : 0;
    if (need == 0 || need > left) return 0;
    uint32_t cp = c & (0x7Fu >> need);
    for (uint32_t i = 1; i < need; i++) {
        if ((p[i] & 0xC0) != 0x80) return 0;
        cp = cp << 6 | (p[i] & 0x3F);
    }
    static const uint32_t least[5] = {0, 0, 0x80, 0x800, 0x10000};
    if (cp < least[need] || cp > 0x10FFFF || (cp >= 0xD800 && cp <= 0xDFFF)) return 0;
    return need;
}

/* The length of the valid UTF-8 sequence at `p`, or 0 (`std.io`, which replaces invalid bytes). */
uint32_t cooper_utf8_width(const unsigned char *p, uint64_t left) {
    return utf8_valid(p, left);
}

/* Whether `len` bytes at `data` are valid UTF-8: 1 if so, 0 if not. */
int32_t cooper_utf8_valid(const char *data, uint64_t len) {
    for (uint64_t i = 0; i < len;) {
        uint64_t word;
        if (len - i >= 8 && (memcpy(&word, data + i, 8), (word & 0x8080808080808080ull) == 0)) {
            i += 8;
            continue;
        }
        uint32_t n = utf8_valid((const unsigned char *)data + i, len - i);
        if (n == 0) return 0;
        i += n;
    }
    return 1;
}

/* A string copied from the C string `c` up to its NUL, written to `out`; empty when `c`
   is null. Bytes that are not valid UTF-8 become U+FFFD, so a string is always valid. */
void cooper_from_cstring(const char *c, CooperString *out) {
    uint64_t len = c ? strlen(c) : 0;
    char *data = cooper_alloc(len * 3, NULL);
    uint64_t at = 0;
    for (uint64_t i = 0; i < len;) {
        uint32_t n = utf8_valid((const unsigned char *)c + i, len - i);
        if (n == 0) {
            memcpy(data + at, "\xEF\xBF\xBD", 3);
            at += 3;
            i += 1;
        } else {
            memcpy(data + at, c + i, n);
            at += n;
            i += n;
        }
    }
    out->data = data;
    out->len = at;
}

/* The offset of the first occurrence of the `nlen` bytes at `needle` in the `hlen` bytes at
   `hay`, or -1 if there is none (`string.find`). */
int64_t cooper_string_find(const char *hay, int64_t hlen, const char *needle, int64_t nlen) {
    if (nlen == 0) return 0;
    if (nlen > hlen) return -1;
    const char *last = hay + (hlen - nlen);
    for (const char *p = hay; p <= last; p++) {
        p = memchr(p, needle[0], (size_t)(last - p) + 1);
        if (p == NULL) return -1;
        if (memcmp(p + 1, needle + 1, (size_t)nlen - 1) == 0) return p - hay;
    }
    return -1;
}

/* Whether byte offset `pos` of a string starts a char or is its end: 1 if so, 0 if it is
   inside a multi-byte sequence. */
int32_t cooper_char_boundary(const char *data, uint64_t len, uint64_t pos) {
    return pos >= len || ((unsigned char)data[pos] & 0xC0) != 0x80;
}

/* A copy of the `n` bytes at `p`, as array storage; generated code rejects a negative
   `n`. Bytes read through a null `p` are zero, as loads through nil are. */
void *cooper_copy_bytes(const void *p, int64_t n, int32_t local) {
    void *bytes = alloc_in((size_t)n, NULL, local);
    if (p && n) memcpy(bytes, p, (size_t)n);
    return bytes;
}

/* A fresh string holding the `len` bytes at `text`. */
static void string_of(const char *text, int len, CooperString *out, int32_t local) {
    char *data = alloc_in((size_t)len, NULL, local);
    memcpy(data, text, (size_t)len);
    out->data = data;
    out->len = (uint64_t)len;
}

/* The decimal text of an integer, `value` as signed when `is_signed`, otherwise as the
   unsigned number with the same bits, written to the end of `text`: returns where it starts.
   Two digits at a time, as snprintf's locale handling costs more than the digits. */
static char *int_text(int64_t value, int32_t is_signed, char text[24]) {
    static const char pairs[] = "00010203040506070809101112131415161718192021222324252627282930313233343536373839"
                                "40414243444546474849505152535455565758596061626364656667686970717273747576777879"
                                "8081828384858687888990919293949596979899";
    int negative = is_signed && value < 0;
    uint64_t n = negative ? 0 - (uint64_t)value : (uint64_t)value;
    char *at = text + 24;
    while (n >= 100) {
        at -= 2;
        memcpy(at, pairs + n % 100 * 2, 2);
        n /= 100;
    }
    if (n >= 10) {
        at -= 2;
        memcpy(at, pairs + n * 2, 2);
    } else {
        *--at = (char)('0' + n);
    }
    if (negative) *--at = '-';
    return at;
}

void cooper_format_int(int64_t value, int32_t is_signed, CooperString *out, int32_t local) {
    char text[24];
    char *start = int_text(value, is_signed, text);
    string_of(start, (int)(text + 24 - start), out, local);
}

/* The shortest decimal text that reads back as the same float (an `f32` when
   `is_f32`), so 0.1 prints as "0.1". NaN and infinities print as "nan", "inf", "-inf". */
static int float_text(double value, int32_t is_f32, char text[40]) {
    int len = 0;
    for (int precision = 1; precision <= 17; precision++) {
        len = snprintf(text, 40, "%.*g", precision, value);
        if (is_f32 ? strtof(text, NULL) == (float)value : strtod(text, NULL) == value) {
            break;
        }
    }
    return len;
}

void cooper_format_float(double value, int32_t is_f32, CooperString *out, int32_t local) {
    char text[40];
    string_of(text, float_text(value, is_f32, text), out, local);
}

/* --- Formatting any value (`string(x)`) ---
   Generated formatters append a value's text to one buffer, which the formatting then
   copies out as a string. A value that can hold pointers is formatted twice. The first
   pass finds the pointer targets reached more than once (through a cycle or sharing);
   the second, whose text is kept, labels each such target where it is expanded
   (`#1=&...`) and shows the label wherever it is reached again (`#1`). Each pass expands
   a target at most once, and at most FORMAT_DEPTH pointers deep (`...` past that), so
   every value formats in time proportional to its size. Formatting runs no program code,
   so formattings never interleave. */

#define FORMAT_DEPTH 64

typedef struct {
    const void *target;
    int32_t shared;
    int32_t label;   /* 0 until labelled in the printing pass */
    int32_t printed; /* expanded in the printing pass */
} FormatEntry;

/* Per-M state: a formatting runs on one M start to end, holding it (cooper_acquire_m) from
   cooper_format_begin to cooper_format_take or cooper_format_release. One thread-local
   variable, so that each function looks up the thread's state once. */
static _Thread_local struct {
    FormatEntry *entries;
    uint64_t capacity;
    uint64_t count;
    int depth;
    int printing;
    int32_t labels;
    char *text;
    uint64_t len;
    uint64_t room;
} format;

static FormatEntry *format_find(const void *p) {
    if (format.capacity == 0) return NULL;
    uint64_t mask = format.capacity - 1;
    uint64_t i = ((uint64_t)(uintptr_t)p * 0x9E3779B97F4A7C15ull >> 32) & mask;
    while (format.entries[i].target && format.entries[i].target != p) i = (i + 1) & mask;
    return &format.entries[i];
}

/* The entry of `p`, added if absent. */
static FormatEntry *format_entry(const void *p) {
    if (format.count * 2 >= format.capacity) {
        FormatEntry *old = format.entries;
        uint64_t old_capacity = format.capacity;
        format.capacity = old_capacity ? old_capacity * 2 : 64;
        format.entries = calloc(format.capacity, sizeof *format.entries);
        if (format.entries == NULL) cooper_panic("out of memory");
        for (uint64_t i = 0; i < old_capacity; i++) {
            if (old[i].target) *format_find(old[i].target) = old[i];
        }
        free(old);
    }
    FormatEntry *entry = format_find(p);
    if (!entry->target) {
        entry->target = p;
        format.count++;
    }
    return entry;
}

/* Start formatting a value: its first (or only) pass. */
void cooper_format_begin(void) {
    cooper_acquire_m();
    if (format.count) memset(format.entries, 0, format.capacity * sizeof *format.entries);
    format.count = 0;
    format.depth = 0;
    format.printing = 0;
    format.labels = 0;
    format.len = 0;
}

/* Start the printing pass, discarding the first pass's text. */
void cooper_format_print(void) {
    format.depth = 0;
    format.printing = 1;
    format.len = 0;
}

/* The formatted text, as a fresh string. */
void cooper_format_take(CooperString *out, int32_t local) {
    char *data = alloc_in(format.len, NULL, local);
    if (format.len) memcpy(data, format.text, format.len);
    out->data = data;
    out->len = format.len;
    cooper_release_m();
}

/* The formatted text in place, for copying out before cooper_format_release. */
void cooper_format_view(CooperString *out) {
    out->data = format.text;
    out->len = format.len;
}

void cooper_format_release(void) {
    cooper_release_m();
}

/* Whether to expand the target of the non-null pointer `p`; if so, the expansion ends
   with cooper_format_leave. */
int32_t cooper_format_enter(const void *p) {
    if (format.depth >= FORMAT_DEPTH) return 0;
    if (format.printing) {
        FormatEntry *entry = format_find(p);
        if (entry && entry->target && entry->printed) return 0;
        if (entry && entry->target) entry->printed = 1;
    } else {
        FormatEntry *entry = format_entry(p);
        if (entry->shared++) return 0;
    }
    format.depth++;
    return 1;
}

void cooper_format_leave(void) {
    format.depth--;
}

/* Append `len` bytes to the text. */
void cooper_format_text(const char *data, uint64_t len) {
    if (format.len + len > format.room) {
        uint64_t room = format.room ? format.room : 256;
        while (room < format.len + len) room *= 2;
        format.text = realloc(format.text, room);
        if (format.text == NULL) cooper_panic("out of memory");
        format.room = room;
    }
    if (len) memcpy(format.text + format.len, data, len);
    format.len += len;
}

/* Append an integer's decimal text (see cooper_format_int). */
void cooper_format_append_int(int64_t value, int32_t is_signed) {
    char text[24];
    char *start = int_text(value, is_signed, text);
    cooper_format_text(start, (uint64_t)(text + 24 - start));
}

/* Append a float's text (see cooper_format_float). */
void cooper_format_append_float(double value, int32_t is_f32) {
    char text[40];
    cooper_format_text(text, (uint64_t)float_text(value, is_f32, text));
}

/* Append a string as a quoted literal: `"` and `\` escaped, and the control characters
   Cooper literals spell (`\n`, `\t`, `\r`, `\0`) written as escapes. */
void cooper_format_quoted(const char *data, uint64_t len) {
    cooper_format_text("\"", 1);
    uint64_t run = 0;
    for (uint64_t i = 0; i < len; i++) {
        char c = data[i];
        const char *escape = c == '"' ? "\\\"" : c == '\\' ? "\\\\" : c == '\n' ? "\\n"
                           : c == '\t' ? "\\t" : c == '\r' ? "\\r" : c == '\0' ? "\\0" : NULL;
        if (escape) {
            cooper_format_text(data + run, i - run);
            cooper_format_text(escape, 2);
            run = i + 1;
        }
    }
    cooper_format_text(data + run, len - run);
    cooper_format_text("\"", 1);
}

/* Append the label of an expanded target: `#n=` if it is shared, numbered in printing
   order; nothing otherwise. */
void cooper_format_label(const void *p) {
    FormatEntry *entry = format.printing ? format_find(p) : NULL;
    if (!entry || !entry->target || entry->shared < 2) return;
    entry->label = ++format.labels;
    char buffer[16];
    cooper_format_text(buffer, (uint64_t)snprintf(buffer, sizeof buffer, "#%d=", entry->label));
}

/* Append a target not expanded: its label, or `...` past the depth limit. */
void cooper_format_reference(const void *p) {
    FormatEntry *entry = format.printing ? format_find(p) : NULL;
    if (!entry || !entry->target || !entry->label) {
        cooper_format_text("...", 3);
        return;
    }
    char buffer[16];
    cooper_format_text(buffer, (uint64_t)snprintf(buffer, sizeof buffer, "#%d", entry->label));
}

/* --- Format specs in string holes --- */

/* The low `bits` bits of `value` in base `radix` (2, 8, or 16), uppercase when `upper`:
   a negative number shows as its two's complement. */
void cooper_format_radix(uint64_t value, int32_t bits, int32_t radix, int32_t upper, CooperString *out,
                         int32_t local) {
    if (bits < 64) value &= ((uint64_t)1 << bits) - 1;
    const char *digits = upper ? "0123456789ABCDEF" : "0123456789abcdef";
    char buffer[64];
    int at = 64;
    do {
        buffer[--at] = digits[value % (uint64_t)radix];
        value /= (uint64_t)radix;
    } while (value);
    string_of(buffer + at, 64 - at, out, local);
}

/* `value` with `precision` digits after the point. */
void cooper_format_fixed(double value, int32_t precision, CooperString *out, int32_t local) {
    int len = snprintf(NULL, 0, "%.*f", precision, value);
    char *text = alloc_in((size_t)len + 1, NULL, local);
    snprintf(text, (size_t)len + 1, "%.*f", precision, value);
    out->data = text;
    out->len = (uint64_t)len;
}

/* The UTF-8 encoding of code point `c` into `buffer`, returning its length. */
static int utf8_encode(uint32_t c, char *buffer) {
    if (c < 0x80) { buffer[0] = (char)c; return 1; }
    if (c < 0x800) { buffer[0] = (char)(0xC0 | c >> 6); buffer[1] = (char)(0x80 | (c & 0x3F)); return 2; }
    if (c < 0x10000) {
        buffer[0] = (char)(0xE0 | c >> 12); buffer[1] = (char)(0x80 | (c >> 6 & 0x3F));
        buffer[2] = (char)(0x80 | (c & 0x3F)); return 3;
    }
    buffer[0] = (char)(0xF0 | c >> 18); buffer[1] = (char)(0x80 | (c >> 12 & 0x3F));
    buffer[2] = (char)(0x80 | (c >> 6 & 0x3F)); buffer[3] = (char)(0x80 | (c & 0x3F)); return 4;
}

/* The text of a char: its UTF-8 bytes. */
void cooper_format_char(uint32_t c, CooperString *out, int32_t local) {
    char bytes[4];
    int len = utf8_encode(c, bytes);
    char *data = alloc_in((uint64_t)len, NULL, local);
    memcpy(data, bytes, (size_t)len);
    out->data = data;
    out->len = (uint64_t)len;
}

/* Append a char inside a formatted value as a quoted literal: `'a'`, with `'` and `\` and
   the control characters Cooper literals spell escaped. */
void cooper_format_append_char(uint32_t c) {
    const char *escape = c == '\'' ? "\\'" : c == '\\' ? "\\\\" : c == '\n' ? "\\n"
                       : c == '\t' ? "\\t" : c == '\r' ? "\\r" : c == 0 ? "\\0" : NULL;
    cooper_format_text("'", 1);
    if (escape) {
        cooper_format_text(escape, 2);
    } else {
        char bytes[4];
        cooper_format_text(bytes, (uint64_t)utf8_encode(c, bytes));
    }
    cooper_format_text("'", 1);
}

/* The char starting at byte `pos` of a string, and its width in bytes in `*width`. A
   malformed sequence decodes as U+FFFD, one byte wide. */
uint32_t cooper_decode_char(const char *data, uint64_t len, uint64_t pos, uint32_t *width) {
    const unsigned char *p = (const unsigned char *)data + pos;
    uint64_t left = len - pos;
    uint32_t c = p[0];
    uint32_t need = c < 0x80 ? 1 : (c & 0xE0) == 0xC0 ? 2 : (c & 0xF0) == 0xE0 ? 3 : (c & 0xF8) == 0xF0 ? 4 : 0;
    if (need == 0 || need > left) { *width = 1; return 0xFFFD; }
    if (need > 1) {
        c &= 0x7Fu >> need;
        for (uint32_t i = 1; i < need; i++) {
            if ((p[i] & 0xC0) != 0x80) { *width = 1; return 0xFFFD; }
            c = c << 6 | (p[i] & 0x3F);
        }
    }
    *width = need;
    return c;
}

/* `text` padded to at least `width` characters (code points): with `fill` after it
   (`align` 0), before it (1), or around it, the odd one after (2); or, when `zero`, with
   zeros after a leading sign. */
void cooper_pad(const char *text, uint64_t len, int64_t width, int32_t align, int32_t fill,
                int32_t zero, CooperString *out, int32_t local) {
    int64_t chars = 0;
    for (uint64_t i = 0; i < len; i++) chars += ((unsigned char)text[i] & 0xC0) != 0x80;
    if (chars >= width) {
        out->data = text;
        out->len = len;
        return;
    }
    int64_t missing = width - chars;
    char fill_bytes[4];
    int fill_len = zero ? 1 : utf8_encode((uint32_t)fill, fill_bytes);
    if (zero) fill_bytes[0] = '0';
    char *padded = alloc_in(len + (uint64_t)(missing * fill_len), NULL, local);
    uint64_t at = 0;
    int64_t before = zero || align == 1 ? missing : align == 2 ? missing / 2 : 0;
    uint64_t start = 0;
    if (zero && len && (text[0] == '-' || text[0] == '+')) padded[at++] = text[start++];
    for (int64_t i = 0; i < before; i++) for (int b = 0; b < fill_len; b++) padded[at++] = fill_bytes[b];
    memcpy(padded + at, text + start, len - start);
    at += len - start;
    for (int64_t i = before; i < missing; i++) for (int b = 0; b < fill_len; b++) padded[at++] = fill_bytes[b];
    out->data = padded;
    out->len = at;
}

/* System calls for `std.io`, which compiled code brackets as C calls that may block (their names start with
   `cooper_blocking_`). They give a negative errno on failure: read in Cooper code, errno could come from another
   call, or from another OS thread, since a thread leaving C may resume on another M. An interrupted call is
   retried. */

int64_t cooper_blocking_read(int32_t fd, void *buf, int64_t count) {
    for (;;) {
        ssize_t n = read(fd, buf, (size_t)count);
        if (n >= 0 || errno != EINTR) return n < 0 ? -errno : n;
    }
}

/* Writes all `count` bytes, giving `count` or a negative errno. */
int64_t cooper_blocking_write(int32_t fd, const char *buf, int64_t count) {
    for (int64_t done = 0; done < count;) {
        ssize_t n = write(fd, buf + done, (size_t)(count - done));
        if (n < 0 && errno != EINTR) return -errno;
        if (n > 0) done += n;
    }
    return count;
}

/* Opens `path` to read (`mode` 0), or creates or truncates it to write (1), giving a descriptor or a negative errno.
   The flags differ between systems, hence the mode. */
int32_t cooper_blocking_open(const char *path, int32_t mode) {
    int flags = O_CLOEXEC | (mode == 0 ? O_RDONLY : O_WRONLY | O_CREAT | O_TRUNC);
    for (;;) {
        int fd = open(path, flags, 0666);
        if (fd >= 0 || errno != EINTR) return fd < 0 ? -errno : fd;
    }
}

/* Not retried when interrupted: on Linux the descriptor is closed even then, and may already be reused. */
int32_t cooper_blocking_close(int32_t fd) {
    return close(fd) < 0 ? -errno : 0;
}

/* The description of the errno value `code`, NUL-terminated in the `len` bytes at `buf` (`io.message`). Not
   `strerror`, which may describe an unknown value in one buffer shared by all threads. */
void cooper_strerror(int32_t code, char *buf, uint64_t len) {
    if (strerror_r(code, buf, len) != 0) snprintf(buf, len, "Unknown error %d", code);
}
