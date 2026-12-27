// VioletOS on the Pixel 10a: the first instructions. The bootloader starts this image as it would
// start Linux (the arm64 boot protocol): one processor, at EL2, translation and data cache off,
// x0 = the device tree. Everything after the setup of EL2 runs at EL1, as the kernel does.
#include "sysregs.h"

    .section .text.head, "ax"
    .globl _start
_start:
    b       entry
    .long   0
    .quad   0                       // text_offset: from a 2 MiB boundary
    .quad   _image_end - _start
    .quad   0xa                     // little-endian, 4 KiB pages, anywhere in memory
    .quad   0, 0, 0
    .ascii  "ARM\x64"
    .long   0

// Leave EL2 for EL1 (label \next), with nothing of EL1's trapped and nothing left over from the
// bootloader's own EL2. Armv9.2 cores: the trap registers of later extensions start unknown.
.macro  leave_el2 next
    mov     x9, #(1 << 31)          // EL1 is AArch64
    orr     x9, x9, #(3 << 40)      // its pointer authentication is its own
    msr     hcr_el2, x9
    isb
    msr     vttbr_el2, xzr
    msr     hstr_el2, xzr
    mov     x9, #0x33ff             // floating point is EL1's (SVE stays off: cpacr_el1 below)
    msr     cptr_el2, x9
    mov     x9, #3                  // so are the physical counter and timer
    msr     cnthctl_el2, x9
    msr     cntvoff_el2, xzr
    mrs     x9, pmcr_el0            // and all its event counters
    ubfx    x9, x9, #11, #5
    msr     mdcr_el2, x9
    mrs     x9, midr_el1
    msr     vpidr_el2, x9
    mrs     x9, mpidr_el1
    msr     vmpidr_el2, x9
    mrs     x9, id_aa64mmfr0_el1    // fine-grained traps
    ubfx    x9, x9, #56, #4
    cbz     x9, 1f
    msr     HFGRTR_EL2, xzr
    msr     HFGWTR_EL2, xzr
    msr     HFGITR_EL2, xzr
    msr     HDFGRTR_EL2, xzr
    msr     HDFGWTR_EL2, xzr
    mrs     x9, id_aa64pfr0_el1     // and the activity monitors'
    ubfx    x9, x9, #44, #4
    cbz     x9, 1f
    msr     HAFGRTR_EL2, xzr
1:  mrs     x9, ID_AA64MMFR1_EL1    // (not HCRX_EL2: older firmware of this chip traps it and stops)
    ubfx    x10, x9, #16, #4        // limited ordering regions
    cbz     x10, 2f
    msr     LORC_EL1, xzr
2:  mrs     x9, id_aa64pfr0_el1     // the interrupt controller by system registers
    ubfx    x9, x9, #24, #4
    cbz     x9, 3f
    mrs     x9, ICC_SRE_EL2
    orr     x9, x9, #0xf
    msr     ICC_SRE_EL2, x9
    isb
    msr     ICH_HCR_EL2, xzr
3:  ldr     x9, =SCTLR_OFF
    msr     sctlr_el1, x9
    mov     x9, #0x3c5              // EL1 with its own stack pointer, everything masked
    msr     spsr_el2, x9
    adr     x9, \next
    msr     elr_el2, x9
    isb
    tlbi    alle1
    dsb     sy
    isb
    eret
.endm

// What EL1 itself leaves unknown and the kernel does not set.
.macro  tidy_el1
    mov     x9, #(3 << 20)          // floating point on; SVE and the trace unit trapped
    msr     cpacr_el1, x9
    msr     cntkctl_el1, xzr
    msr     cntp_ctl_el0, xzr
    msr     cntv_ctl_el0, xzr
    msr     mdscr_el1, xzr
    msr     contextidr_el1, xzr
    adrp    x9, vectors
    add     x9, x9, :lo12:vectors
    msr     vbar_el1, x9
    isb
.endm

entry:
    msr     daifset, #0xf
    mov     x19, x0                 // the device tree
    mrs     x20, CurrentEL
    lsr     x20, x20, #2
    cmp     x20, #2
    b.ne    start
    leave_el2 start

start:
    ldr     x9, =SCTLR_OFF          // also when entered at EL1
    msr     sctlr_el1, x9
    isb
    tidy_el1
    // The image is linked at 0 and runs wherever it was put: add that to the addresses in it.
    adrp    x21, _start
    adrp    x1, _rela_start
    add     x1, x1, :lo12:_rela_start
    adrp    x2, _rela_end
    add     x2, x2, :lo12:_rela_end
0:  cmp     x1, x2
    b.hs    1f
    ldp     x3, x4, [x1], #16
    ldr     x5, [x1], #8
    cmp     w4, #1027               // R_AARCH64_RELATIVE, the only kind (build.py checks)
    b.ne    0b
    add     x5, x5, x21
    str     x5, [x21, x3]
    b       0b
1:  adrp    x1, _bss_start
    add     x1, x1, :lo12:_bss_start
    adrp    x2, _bss_end
    add     x2, x2, :lo12:_bss_end
0:  cmp     x1, x2
    b.hs    1f
    stp     xzr, xzr, [x1], #16
    b       0b
1:  // The caches are off: throw away what they may still hold of the memory just written.
    adrp    x1, _data_start
    add     x1, x1, :lo12:_data_start
    adrp    x2, _bss_end
    add     x2, x2, :lo12:_bss_end
    dsb     sy
0:  dc      ivac, x1
    add     x1, x1, #64
    cmp     x1, x2
    b.lo    0b
    dsb     sy
    adrp    x1, _stack_top
    add     x1, x1, :lo12:_stack_top
    mov     sp, x1
    mov     x0, x19
    mov     x1, x21
    adrp    x2, _image_end
    add     x2, x2, :lo12:_image_end
    mov     x3, x20
    bl      loader_main
    b       .

fault:
    mrs     x0, esr_el1
    mrs     x1, elr_el1
    mrs     x2, far_el1
    adrp    x5, _stack_top
    add     x5, x5, :lo12:_stack_top
    mov     sp, x5
    bl      loader_fault
    b       .

    .balign 2048
vectors:
    .rept   7
    b       fault
    .balign 128
    .endr
    mrs     x0, esr_el1             // an SError: `refused` alone lets one in, and this is its answer
    ret
    .balign 128
    .rept   8
    b       fault
    .balign 128
    .endr

// refused(): was an access refused since the last look? The phone may say so late, with an SError,
// which waits until here. Its syndrome, or 0.
    .globl refused
refused:
    mov     x0, #0
    dsb     sy
    isb
    msr     daifclr, #4
    isb
    msr     daifset, #4
    ret

// The other processors arrive here from the firmware (PSCI), as this one did, with x0 = their
// number; caches off, no stack. `handoff` (main.rs) was written back to memory for them.
    .globl secondary_entry
secondary_entry:
    msr     daifset, #0xf
    mov     x19, x0
    mrs     x9, CurrentEL
    cmp     x9, #(2 << 2)
    b.ne    secondary
    leave_el2 secondary
secondary:
    tidy_el1
    adrp    x20, handoff
    add     x20, x20, :lo12:handoff
    ldp     x1, x2, [x20, #0]       // MAIR, TCR
    ldp     x3, x4, [x20, #16]      // TTBR0, TTBR1
    msr     mair_el1, x1
    msr     tcr_el1, x2
    msr     ttbr0_el1, x3
    msr     ttbr1_el1, x4
    isb
    tlbi    vmalle1
    ic      iallu
    dsb     sy
    isb
    ldr     x9, =SCTLR_ON
    msr     sctlr_el1, x9
    isb
    add     x9, x20, #128           // handoff.here[number]
    mrs     x10, mpidr_el1
    str     x10, [x9, x19, lsl #3]
    dsb     sy
    sev
    add     x9, x20, #72            // handoff.go: once all are here
0:  ldar    x10, [x9]
    cbnz    x10, 1f
    wfe
    b       0b
1:  mov     x0, x19

// enter_kernel(number): seL4's own contract, the same on every processor.
    .globl enter_kernel
enter_kernel:
    adrp    x20, handoff
    add     x20, x20, :lo12:handoff
    msr     tpidr_el1, x0           // the processor's number
    dsb     sy
    ic      iallu
    dsb     sy
    isb
    ldp     x0, x1, [x20, #32]      // the supervisor's image in memory
    ldp     x2, x3, [x20, #48]      // from its addresses to memory's, and its entry
    mov     x4, #0                  // no device tree
    mov     x5, #0
    ldr     x6, [x20, #64]
    br      x6

// translate(mair, tcr, ttbr0, ttbr1): translation and caches on.
    .globl translate
translate:
    dsb     sy
    msr     mair_el1, x0
    msr     tcr_el1, x1
    msr     ttbr0_el1, x2
    msr     ttbr1_el1, x3
    isb
    tlbi    vmalle1
    ic      iallu
    dsb     sy
    isb
    ldr     x9, =SCTLR_ON
    msr     sctlr_el1, x9
    isb
    ret

// firmware(function, a, b, c): one call to the secure world.
    .globl firmware
firmware:
    dsb     sy
    smc     #0
    ret
