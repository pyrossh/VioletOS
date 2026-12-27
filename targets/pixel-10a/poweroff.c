#include <sel4/sel4.h>

// Power's two firmware calls (pixel_supervisor.h): each capability is for one function of PSCI.
static void firmware(seL4_CPtr cap, seL4_Word function) {
    seL4_ARM_SMCContext args = { .x0 = function }, answer = {0};
    __asm__ volatile("dsb sy" ::: "memory");
    seL4_ARM_SMC_Call(cap, &args, &answer);
}
void pixel_off(void) { firmware(14, 0x84000008); }
void pixel_restart(void) { firmware(16, 0x84000009); }
