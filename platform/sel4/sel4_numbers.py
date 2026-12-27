"""The kernel's numbers for sel4.rs: `rust(cc, incs)` reads them out of a kernel build's libsel4 headers.

They are enumerators, so the C compiler has to say what they are: each becomes a line in the
assembly it writes for a file that includes sel4/sel4.h.
"""
import re
import subprocess
import tempfile
from pathlib import Path

NUMBERS = {
    "SYS_CALL": "seL4_SysCall", "SYS_SEND": "seL4_SysSend", "SYS_RECV": "seL4_SysRecv", "SYS_NBRECV": "seL4_SysNBRecv",
    "SYS_REPLY": "seL4_SysReply", "SYS_YIELD": "seL4_SysYield", "SYS_NBSEND": "seL4_SysNBSend",
    "SYS_DEBUG_PUT": "seL4_SysDebugPutChar",
    "UNTYPED_RETYPE": "UntypedRetype",
    "CNODE_COPY": "CNodeCopy", "CNODE_MINT": "CNodeMint", "CNODE_MOVE": "CNodeMove", "CNODE_DELETE": "CNodeDelete",
    "CNODE_REVOKE": "CNodeRevoke", "CNODE_SAVE_CALLER": "CNodeSaveCaller",
    "TCB_CONFIGURE": "TCBConfigure", "TCB_WRITE_REGISTERS": "TCBWriteRegisters", "TCB_SET_PRIORITY": "TCBSetPriority",
    "TCB_SET_MC_PRIORITY": "TCBSetMCPriority", "TCB_SET_AFFINITY": "TCBSetAffinity",
    "TCB_BIND_NOTIFICATION": "TCBBindNotification", "TCB_UNBIND_NOTIFICATION": "TCBUnbindNotification",
    "TCB_SUSPEND": "TCBSuspend", "TCB_RESUME": "TCBResume", "TCB_SET_FLAGS": "TCBSetFlags",
    "IRQ_ACK": "IRQAckIRQ", "IRQ_SET_NOTIFICATION": "IRQSetIRQHandler", "IRQ_HANDLER": "IRQIssueIRQHandler",
    "IRQ_HANDLER_TRIGGER": "ARMIRQIssueIRQHandlerTrigger", "IRQ_HANDLER_TRIGGER_CORE": "ARMIRQIssueIRQHandlerTriggerCore",
    "PAGE_MAP": "ARMPageMap", "PAGE_UNMAP": "ARMPageUnmap", "PAGE_INVALIDATE": "ARMPageInvalidate_Data",
    "PAGE_CLEAN_INVALIDATE": "ARMPageCleanInvalidate_Data", "PAGE_UNIFY": "ARMPageUnify_Instruction",
    "PAGE_ADDRESS": "ARMPageGetAddress", "PAGE_TABLE_MAP": "ARMPageTableMap", "PAGE_TABLE_UNMAP": "ARMPageTableUnmap",
    "ASID_POOL_ASSIGN": "ARMASIDPoolAssign", "SMC_CALL": "ARMSMCCall",
    "OBJECT_UNTYPED": "seL4_UntypedObject", "OBJECT_TCB": "seL4_TCBObject", "OBJECT_ENDPOINT": "seL4_EndpointObject",
    "OBJECT_NOTIFICATION": "seL4_NotificationObject", "OBJECT_CNODE": "seL4_CapTableObject",
    "OBJECT_VSPACE": "seL4_ARM_VSpaceObject", "OBJECT_PAGE_TABLE": "seL4_ARM_PageTableObject",
    "OBJECT_SMALL_PAGE": "seL4_ARM_SmallPageObject", "OBJECT_LARGE_PAGE": "seL4_ARM_LargePageObject",
    "OBJECT_HUGE_PAGE": "seL4_ARM_HugePageObject",
    "CORES": "CONFIG_MAX_NUM_NODES", "ASID_POOL_BITS": "seL4_ASIDPoolBits",
    # The most untyped memories the kernel tells the first thread of, and objects one retype makes.
    "BOOT_UNTYPEDS": "CONFIG_MAX_NUM_BOOTINFO_UNTYPED_CAPS", "RETYPE_MOST": "CONFIG_RETYPE_FAN_OUT_LIMIT",
    "MIN_UNTYPED_BITS": "seL4_MinUntypedBits", "MAX_UNTYPED_BITS": "seL4_MaxUntypedBits",
    # A fault's label when an address was not mapped.
    "FAULT_VM": "seL4_Fault_VMFault",
    # The flag that lets a thread program the timer (kernel/sel4/aarch64/ellis-timer.patch).
    "FLAG_TIMER": "seL4_TCBFlag_ellisTimer",
}
# What only some kernels have, and what says so; it is 0 in the others. A kernel for one core has no affinity.
ONLY_WITH = {
    "TCB_SET_AFFINITY": "CONFIG_ENABLE_SMP_SUPPORT", "IRQ_HANDLER_TRIGGER_CORE": "CONFIG_ENABLE_SMP_SUPPORT",
    "FLAG_TIMER": "CONFIG_ELLIS_TIMER_GRANT", "SYS_DEBUG_PUT": "CONFIG_PRINTING",
}
WORDS32 = {"CORES", "ASID_POOL_BITS", "MIN_UNTYPED_BITS", "MAX_UNTYPED_BITS"}
COUNTS = {"BOOT_UNTYPEDS", "RETYPE_MOST"}
# What sel4.rs takes for granted.
CHECKS = """
#ifdef CONFIG_KERNEL_MCS
#error "sel4.rs is for kernels without MCS"
#endif
_Static_assert(sizeof(seL4_Word) == 8, "64-bit words");
_Static_assert(sizeof(seL4_UserContext) == 36 * 8, "sel4.rs REGISTERS");
_Static_assert(__builtin_offsetof(seL4_IPCBuffer, msg) == 8 && seL4_MsgMaxLength == 120, "sel4.rs Buffer");
_Static_assert(__builtin_offsetof(seL4_IPCBuffer, caps_or_badges) == 976, "sel4.rs Buffer");
_Static_assert(seL4_ARM_Default_VMAttributes == 3 && seL4_ARM_ExecuteNever == 4 && seL4_ARM_PageCacheable == 1,
               "sel4.rs CACHED, EXECUTE_NEVER, CACHEABLE");
_Static_assert(seL4_CapInitThreadTCB == 1 && seL4_CapInitThreadCNode == 2 && seL4_CapInitThreadVSpace == 3 &&
                   seL4_CapIRQControl == 4 && seL4_CapInitThreadASIDPool == 6 && seL4_CapSMC == 15, "sel4.rs first");
_Static_assert(seL4_FailedLookup == 6, "sel4.rs FAILED_LOOKUP");
_Static_assert(seL4_PageBits == 12 && seL4_LargePageBits == 21 && seL4_HugePageBits == 30, "the supervisor's frame sizes");
_Static_assert(__builtin_offsetof(seL4_BootInfo, numNodes) == 16 && __builtin_offsetof(seL4_BootInfo, ipcBuffer) == 32 &&
                   __builtin_offsetof(seL4_BootInfo, empty) == 40 && __builtin_offsetof(seL4_BootInfo, untyped) == 152 &&
                   __builtin_offsetof(seL4_BootInfo, untypedList) == 168 && sizeof(seL4_UntypedDesc) == 16,
               "sel4.rs BootInfo");
"""


def source():
    def line(name, value):
        return f'  __asm__("\\n//violet {name} %0\\n" :: "i"((long long)({value})));'
    lines = [f"#ifdef {ONLY_WITH[name]}\n{line(name, value)}\n#else\n{line(name, 0)}\n#endif" if name in ONLY_WITH
             else line(name, value) for name, value in NUMBERS.items()]
    return "#include <sel4/sel4.h>\n" + CHECKS + "void numbers(void) {\n" + "\n".join(lines) + "\n}\n"


def rust(cc, incs):
    """The Rust constants for the kernel whose libsel4 headers `incs` (-I flags) names."""
    with tempfile.TemporaryDirectory(prefix="violet-sel4-") as work:
        path = Path(work, "numbers.c")
        path.write_text(source())
        text = subprocess.run([str(cc), "--target=aarch64-none-elf", "-mgeneral-regs-only", "-ffreestanding", "-O1", "-w",
                               *map(str, incs), "-S", str(path), "-o", "-"], check=True, capture_output=True, text=True).stdout
    found = dict(re.findall(r"^\s*//violet (\w+) #?(-?\d+)$", text, re.M))
    if set(found) != set(NUMBERS):
        raise ValueError(f"libsel4 does not say {sorted(set(NUMBERS) - set(found))}")
    return constants(found)


def constants(values):
    out = ["// The numbers of this board's kernel (platform/sel4/sel4_numbers.py)."]
    for name in NUMBERS:
        kind = ("i64" if name.startswith("SYS_") else "u32" if name.startswith("OBJECT_") or name in WORDS32
                else "usize" if name in COUNTS else "u64")
        out.append(f"pub const {name}: {kind} = {values[name]};")
    return "\n".join(out) + "\n"


def glue(rustc, source, obj, dep, extra=()):
    """The command that compiles one of the objects between a process's Rust and the kernel
    (runtime/transport.rs, runtime/open/sel4.rs, system/procmgr/sel4.rs), with VIOLET_SEL4_RS set.

    They call nothing of the core library that could panic: linked after the process's own LTO,
    there is none left to call, and such a call stops the build."""
    # The crate is named after the object: rustc's own temporary files are too, and packages are built side by side.
    name = re.sub(r"\W", "_", Path(obj).stem) or "glue"
    return [str(rustc), "--edition=2021", "--crate-name", name, "--crate-type=lib", "--target=aarch64-unknown-none", "-Cpanic=abort",
            "-Copt-level=z", "-Ccodegen-units=1", *map(str, extra), f"--emit=dep-info={dep},obj={obj}", str(source)]


def strings(rustc, obj):
    """Compile the C library's functions (loader/strings.rs) to `obj`."""
    source = Path(__file__).resolve().parent / "loader/strings.rs"
    subprocess.run(glue(rustc, source, obj, Path(obj).with_suffix(".d")), check=True)
    return obj


def write(cc, incs, path):
    """Write them to `path`, if they are not there already, and answer it."""
    path, text = Path(path), rust(cc, incs)
    if not path.is_file() or path.read_text() != text:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
    return path
