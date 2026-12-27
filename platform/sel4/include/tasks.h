#pragma once
#include <sel4/config.h>
#undef CONFIG_LIB_SEL4_USE_THREAD_LOCALS
#include <sel4/sel4.h>
#include "platform.h"

enum { TOUCH_EP = 1, STORAGE_EP = 2, IPC_BUFFER = 0x200000, STACK_TOP = 0x140000 };
void touch_map(void);
