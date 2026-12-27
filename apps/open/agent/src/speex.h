/* What SpeexDSP asks of the Agent (echo.rs) where it would ask a C library:
 * included before each of its sources by tools/build_speexdsp.py. */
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
