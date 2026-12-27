// The supervisor's part for the Pixel 10a (system/supervisor/supervisor.c, VIOLET_PIXEL): the memory
// that is not a shared page, the display's interrupt, and what the system says of itself in the RAM
// console, which Android shows after the next restart (README.md, "If it does not start").
#pragma once

// memory.rs has the same addresses; tests/integration compares the two.
#define PIXEL_KEYS 0x154d0000u
#define PIXEL_TIME 0x49100000u        // from the loader to the Open Runtime
#define PIXEL_PICTURE 0xd5000000ul    // Display draws here (720 x 1600)
#define PIXEL_PICTURE_BYTES 0x600000u
#define PIXEL_PANEL 0xd6000000ul      // and the panel is fed from these two (1080 x 2424)
#define PIXEL_PANEL_STEP 0x1000000u
#define PIXEL_PANEL_BYTES 0xc00000u
#define PIXEL_POOL 0x880000000ul      // the open apps' pages: 2 GiB
#define PIXEL_DISK 0x900000000ul      // Storage's disk: memory
#define PIXEL_DISK_BYTES 0x20000000u

enum {
  PIXEL_DISPLAY_PICTURE = 0x08000000, PIXEL_DISPLAY_PANEL = 0x10000000, // panel.rs
  PIXEL_STORAGE_DISK = 0x40000000,                                      // ramdisk.rs
  PIXEL_AUDIO_KEYS = 0x09001000,                                        // audio.rs
  PIXEL_FRAME_IRQ = 275,                                                // dpu.rs START_IRQ
  PIXEL_SMC_OFF = 14, PIXEL_SMC_RESTART = 16,                           // poweroff.c
  PIXEL_LOG_VA = 0x0c0d0000,
};
#define PSCI_OFF 0x84000008u
#define PSCI_RESTART 0x84000009u

static seL4_CPtr pixel_frame_irq;
static volatile const unsigned *pixel_runtime_log;
static unsigned pixel_log_read;

static void pixel_say(const char *s) {
  while (*s) seL4_DebugPutChar(*s++);
}
static void pixel_number(seL4_Word v) {
  seL4_DebugPutChar(' ');
  for (int at = 60; at >= 0; at -= 4)
    if (v >> at || !at) seL4_DebugPutChar("0123456789abcdef"[v >> at & 15]);
}
// What the Open Runtime and its apps wrote since the last time (runtime/open/mod.rs `Log`).
static void pixel_log(void) {
  volatile const unsigned *ring = pixel_runtime_log;
  enum { SIZE = PAGE - 8 };
  if (!ring || ring[0] != 0x474f4c4f) return;
  unsigned head = ring[1];
  __sync_synchronize();
  if (head < pixel_log_read) pixel_log_read = 0; // it started again
  if (head - pixel_log_read > SIZE) pixel_log_read = head - SIZE;
  while (pixel_log_read != head) seL4_DebugPutChar(((volatile const char *)ring)[8 + pixel_log_read++ % SIZE]);
}
static void pixel_fault(void) {
  pixel_log();
  pixel_say("supervisor: fault in");
  for (unsigned i = 0; i < 6; i++) pixel_number(last_fault[i]);
  pixel_say("\n");
}
// The supervisor cannot go on (stop, memory.h): say where, and restart the phone.
static void pixel_on_stop(void) {
  pixel_log();
  pixel_say("supervisor: stopped at");
  pixel_number(stop_caller);
  pixel_say(", line and error");
  pixel_number(check_failed[0]);
  pixel_number(check_failed[1]);
  pixel_say(", restarting\n");
  unsigned long long from = vm_counter();
  while (vm_counter() - from < 5ull * vm_counter_frequency()) seL4_Yield();
  seL4_ARM_SMCContext args = {.x0 = PSCI_RESTART}, answer = {0};
  seL4_ARM_SMC_Call(seL4_CapSMC, &args, &answer);
}

static bool pixel_read_only(unsigned pa) { return pa == PIXEL_KEYS || pa == PIXEL_TIME; }

static void pixel_pool(void) {
  for (unsigned i = 0; i < 4; i++) give_pm(PM_SLOT_POOL + i, device_untyped(PIXEL_POOL + ((seL4_Word)i << 29), 29));
}

// `bytes` of memory from pa, in 2 MiB frames.
static void pixel_memory(unsigned id, seL4_Word pa, seL4_Word va, unsigned bytes) {
  if (!procs[id].task.pd) return;
  mapping = &procs[id].task;
  device_attrs = seL4_ARM_PageCacheable;
  for (unsigned off = 0; off < bytes; off += 1u << 21) map_device_rights(pa + off, va + off, 21, seL4_AllRights);
  device_attrs = 0;
}
// A page of the table, read by one more process.
static void pixel_share(unsigned pa, struct task *t, seL4_Word va, seL4_ARM_VMAttributes attrs) {
  if (!t->pd) return;
  for (unsigned i = 0; i < sizeof(devices) / sizeof(*devices); i++)
    if (devices[i].pa == pa) {
      seL4_CPtr copy = next_slot++;
      check(seL4_CNode_Copy(seL4_CapInitThreadCNode, copy, SEL4_DEPTH, seL4_CapInitThreadCNode, devices[i].frame,
                            SEL4_DEPTH, seL4_CanRead));
      check(seL4_ARM_Page_Map(copy, t->pd, va, seL4_CanRead, attrs | seL4_ARM_ExecuteNever));
      return;
    }
  stop();
}

// The start of each frame the panel takes signals Display (panel.rs), which asks for it only
// while it has a picture waiting.
static void pixel_frames(void) {
  if (!display_note || !procs[DISPLAY].task.pd) return;
  seL4_CPtr badged = next_slot++, irq = next_slot++;
  check(seL4_CNode_Mint(seL4_CapInitThreadCNode, badged, SEL4_DEPTH, seL4_CapInitThreadCNode, display_note, SEL4_DEPTH,
                        seL4_AllRights, DISPLAY_FRAME_BADGE));
  check(seL4_IRQControl_GetTriggerCore(seL4_CapIRQControl, PIXEL_FRAME_IRQ, 0, seL4_CapInitThreadCNode, irq, SEL4_DEPTH,
                                       service_core(SERVICE_CORE_DISPLAY, (unsigned)boot->numNodes)));
  pixel_frame_irq = irq;
  check(seL4_IRQHandler_SetNotification(irq, badged));
  check(seL4_CNode_Copy(procs[DISPLAY].task.caps, DISPLAY_SLOT_FRAME_IRQ, CAP_BITS, seL4_CapInitThreadCNode, irq,
                        SEL4_DEPTH, seL4_AllRights));
}

static void pixel_wire(void) {
  pixel_memory(DISPLAY, PIXEL_PICTURE, PIXEL_DISPLAY_PICTURE, PIXEL_PICTURE_BYTES);
  for (unsigned n = 0; n < 2; n++)
    pixel_memory(DISPLAY, PIXEL_PANEL + n * PIXEL_PANEL_STEP, PIXEL_DISPLAY_PANEL + n * PIXEL_PANEL_STEP, PIXEL_PANEL_BYTES);
  pixel_memory(STORAGE, PIXEL_DISK, PIXEL_STORAGE_DISK, PIXEL_DISK_BYTES);
  pixel_frames();
  pixel_share(PIXEL_KEYS, &procs[AUDIO].task, PIXEL_AUDIO_KEYS, 0);
  pixel_share(0x49220000, &bootstrap, PIXEL_LOG_VA, seL4_ARM_PageCacheable);
  pixel_runtime_log = (volatile const unsigned *)PIXEL_LOG_VA;
  // Off and restart are the firmware's (PSCI): Power gets each of these two calls, and no other.
  if (procs[POWER].task.pd) {
    check(seL4_CNode_Mint(procs[POWER].task.caps, PIXEL_SMC_OFF, CAP_BITS, seL4_CapInitThreadCNode, seL4_CapSMC,
                          SEL4_DEPTH, seL4_AllRights, PSCI_OFF));
    check(seL4_CNode_Mint(procs[POWER].task.caps, PIXEL_SMC_RESTART, CAP_BITS, seL4_CapInitThreadCNode, seL4_CapSMC,
                          SEL4_DEPTH, seL4_AllRights, PSCI_RESTART));
  }
  pixel_say("supervisor: wired, generation");
  pixel_number(generation);
  pixel_say(", slots left");
  pixel_number(boot->empty.end - next_slot);
  pixel_say("\n");
}

// Before the system is built again: what the revoke in dismantle() does not take back.
static void pixel_release(void) {
  pixel_runtime_log = 0;
  if (pixel_frame_irq) {
    seL4_CNode_Delete(seL4_CapInitThreadCNode, pixel_frame_irq, SEL4_DEPTH);
    pixel_frame_irq = 0;
  }
}
