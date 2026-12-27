/* What SpeexDSP asks of the Agent (echo.rs) and of Rust's compiler-builtins where
 * it would ask a C library: included before each of its sources by
 * tools/build_speexdsp.py, which gives it empty standard headers. */
#define NULL ((void *)0)
typedef __SIZE_TYPE__ size_t;
void *memcpy(void *to, const void *from, size_t bytes);
void *memmove(void *to, const void *from, size_t bytes);
void *memset(void *at, int value, size_t bytes);
double atan(double x);
double cos(double x);
double exp(double x);
double floor(double x);
double sin(double x);
double sqrt(double x);

/* No print_vec. */
#define RELEASE
#define OVERRIDE_SPEEX_ALLOC
#define OVERRIDE_SPEEX_ALLOC_SCRATCH
#define OVERRIDE_SPEEX_REALLOC
#define OVERRIDE_SPEEX_FREE
#define OVERRIDE_SPEEX_FREE_SCRATCH
#define OVERRIDE_SPEEX_FATAL
#define OVERRIDE_SPEEX_WARNING
#define OVERRIDE_SPEEX_WARNING_INT
#define OVERRIDE_SPEEX_NOTIFY
#define OVERRIDE_SPEEX_PUTC

void *speex_alloc(int size);
void speex_free(void *at);
static inline void speex_warning(const char *text) { (void)text; }
static inline void speex_warning_int(const char *text, int value) { (void)text; (void)value; }
