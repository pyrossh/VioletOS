// In place of libsel4's sel4/sel4_arch/syscalls.h (test_sel4.py): the same functions, whose
// kernel is the test's. A register a stub leaves alone reaches it as 0.
#pragma once
#include <sel4/config.h>
#include <sel4/functions.h>
#include <sel4/types.h>

extern void sel4_traced(long long call, seL4_Word *x0, seL4_Word *tag, seL4_Word regs[4], seL4_IPCBuffer *buffer);

static inline void arm_sys_send(seL4_Word sys, seL4_Word dest, seL4_Word info, seL4_Word mr0, seL4_Word mr1, seL4_Word mr2, seL4_Word mr3) {
  seL4_Word regs[4] = {mr0, mr1, mr2, mr3};
  sel4_traced((long long)sys, &dest, &info, regs, seL4_GetIPCBuffer());
}
static inline void arm_sys_reply(seL4_Word sys, seL4_Word info, seL4_Word mr0, seL4_Word mr1, seL4_Word mr2, seL4_Word mr3) {
  arm_sys_send(sys, 0, info, mr0, mr1, mr2, mr3);
}
static inline void arm_sys_send_null(seL4_Word sys, seL4_Word dest, seL4_Word info) { arm_sys_send(sys, dest, info, 0, 0, 0, 0); }
static inline void arm_sys_null(seL4_Word sys) { arm_sys_send(sys, 0, 0, 0, 0, 0, 0); }
static inline void arm_sys_send_recv(seL4_Word sys, seL4_Word dest, seL4_Word *badge, seL4_Word info_arg, seL4_Word *info, seL4_Word *mr0,
                                     seL4_Word *mr1, seL4_Word *mr2, seL4_Word *mr3, seL4_Word reply) {
  seL4_Word regs[4] = {*mr0, *mr1, *mr2, *mr3};
  (void)reply;
  sel4_traced((long long)sys, &dest, &info_arg, regs, seL4_GetIPCBuffer());
  *badge = dest; *info = info_arg;
  *mr0 = regs[0]; *mr1 = regs[1]; *mr2 = regs[2]; *mr3 = regs[3];
}
static inline void arm_sys_recv(seL4_Word sys, seL4_Word src, seL4_Word *badge, seL4_Word *info, seL4_Word *mr0, seL4_Word *mr1,
                                seL4_Word *mr2, seL4_Word *mr3, seL4_Word reply) {
  *mr0 = *mr1 = *mr2 = *mr3 = 0;
  arm_sys_send_recv(sys, src, badge, 0, info, mr0, mr1, mr2, mr3, reply);
}
