# VioletOS: Google Pixel 10a (stallion, Tensor G4 "zumapro")
declare_platform(pixel10a KernelPlatformPixel10a PLAT_PIXEL10A KernelArchARM)
if(KernelPlatformPixel10a)
    declare_seL4_arch(aarch64)
    # The closest of seL4's own cores: Armv8.2, 40-bit addresses, 64-byte lines,
    # which all three kinds in the phone (Cortex-A520, A720 and X4) run.
    set(KernelArmCortexA55 ON)
    set(KernelArchArmV8a ON)
    set(KernelArmGicV3 ON)
    config_set(KernelARMPlatform ARM_PLAT pixel10a)
    list(APPEND KernelDTSList "src/plat/pixel10a/board.dts")
    # EL0 physical timer granted only to supervisor-flagged threads (timekeeper).
    config_set(KernelEllisTimerGrant ELLIS_TIMER_GRANT ON)
    declare_default_headers(TIMER_FREQUENCY 24576000 MAX_IRQ 1019 NUM_PPI 32
        TIMER drivers/timer/arm_generic.h INTERRUPT_CONTROLLER arch/machine/gic_v3.h)
endif()
add_sources(DEP "KernelPlatformPixel10a" CFILES src/arch/arm/machine/gic_v3.c src/arch/arm/machine/l2c_nop.c)
