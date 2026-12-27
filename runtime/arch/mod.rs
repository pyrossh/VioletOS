//! What the Open Runtime knows of AArch64: a thread's registers as the kernel
//! takes them, the counter behind the clock, and the two things it shares with
//! the apps, the protocol of their calls (native_ops.rs) and the clock page
//! (clock.rs). Pure `no_std` code; tests/host.rs runs it on the host.

#[path = "clock.rs"]
pub mod clock;
#[path = "native_ops.rs"]
pub mod native_ops;

/// Words in the kernel's user context (seL4_UserContext): pc sp spsr x0..x8
/// x16 x17 x18 x29 x30 x9..x15 x19..x28 tpidr_el0 tpidrro_el0.
pub const CONTEXT_WORDS: usize = 36;
/// Where the fields this code sets live in it.
pub const CONTEXT_PC: usize = 0;
pub const CONTEXT_SP: usize = 1;
/// x0, and the arguments after it.
pub const CONTEXT_ARG0: usize = 3;

/// A thread's registers as the kernel reads and writes them (seL4_UserContext).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Context {
    pub words: [u64; CONTEXT_WORDS],
}
/// The fresh context of a thread entering at `pc` with stack `sp` and two
/// arguments. Its status register is 0: EL0t, interrupts enabled.
pub fn start_context(pc: u64, sp: u64, args: [u64; 2]) -> Context {
    let mut context = Context { words: [0; CONTEXT_WORDS] };
    context.words[CONTEXT_PC] = pc;
    context.words[CONTEXT_SP] = sp & !15;
    context.words[CONTEXT_ARG0..CONTEXT_ARG0 + 2].copy_from_slice(&args);
    context
}
