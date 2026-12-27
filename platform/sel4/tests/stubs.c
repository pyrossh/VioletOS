// libsel4's calls, one function each with sel4.rs's parameters (sel4_test.rs compares the two).
// They answer the kernel's error; what else a call gives back goes to `out`.
#include <sel4/sel4.h>
typedef seL4_Word W;
// __sel4_ipc_buffer is transport.rs's, as in a process.

static seL4_CapRights_t rights(W word) { return seL4_CapRights_new(word >> 3 & 1, word >> 2 & 1, word >> 1 & 1, word & 1); }
static void message(const W regs[4]) { for (int i = 0; i < 4; i++) seL4_SetMR(i, regs[i]); }
static W keep(W *out, W badge, seL4_MessageInfo_t info) {
  out[0] = badge; out[1] = info.words[0];
  for (int i = 0; i < 4; i++) out[2 + i] = seL4_GetMR(i);
  return 0;
}
static seL4_MessageInfo_t tag(W label, W words) { return seL4_MessageInfo_new(label, 0, 0, words); }

// a: the arguments in sel4.rs's order.
W c_call(const W *a, W *out) { message(a + 3); return keep(out, 0, seL4_Call(a[0], tag(a[1], a[2]))); }
W c_receive(const W *a, W *out) { W badge = 0; seL4_MessageInfo_t i = seL4_Recv(a[0], &badge); return keep(out, badge, i); }
W c_try_receive(const W *a, W *out) { W badge = 0; seL4_MessageInfo_t i = seL4_NBRecv(a[0], &badge); return keep(out, badge, i); }
W c_reply(const W *a, W *out) { (void)out; message(a + 2); seL4_Reply(tag(a[0], a[1])); return 0; }
W c_send(const W *a, W *out) { (void)out; message(a + 3); seL4_Send(a[0], tag(a[1], a[2])); return 0; }
W c_signal(const W *a, W *out) { (void)out; seL4_Signal(a[0]); return 0; }
W c_try_signal(const W *a, W *out) { (void)out; seL4_NBSend(a[0], tag(0, 0)); return 0; }
W c_yield(const W *a, W *out) { (void)a; (void)out; seL4_Yield(); return 0; }

W c_retype(const W *a, W *out) { (void)out; return seL4_Untyped_Retype(a[0], a[1], a[2], a[3], 0, 0, a[4], 1); }
W c_retype_many(const W *a, W *out) { (void)out; return seL4_Untyped_Retype(a[0], a[1], a[2], a[3], 0, 0, a[4], a[5]); }
W c_cnode_copy(const W *a, W *out) { (void)out; return seL4_CNode_Copy(a[0], a[1], a[2], a[3], a[4], a[5], rights(a[6])); }
W c_cnode_mint(const W *a, W *out) { (void)out; return seL4_CNode_Mint(a[0], a[1], a[2], a[3], a[4], a[5], rights(a[6]), a[7]); }
W c_cnode_move(const W *a, W *out) { (void)out; return seL4_CNode_Move(a[0], a[1], a[2], a[3], a[4], a[5]); }
W c_cnode_delete(const W *a, W *out) { (void)out; return seL4_CNode_Delete(a[0], a[1], a[2]); }
W c_cnode_revoke(const W *a, W *out) { (void)out; return seL4_CNode_Revoke(a[0], a[1], a[2]); }
W c_cnode_save_caller(const W *a, W *out) { (void)out; return seL4_CNode_SaveCaller(a[0], a[1], a[2]); }
W c_page_map(const W *a, W *out) { (void)out; return seL4_ARM_Page_Map(a[0], a[1], a[2], rights(a[3]), (seL4_ARM_VMAttributes)a[4]); }
W c_page_unmap(const W *a, W *out) { (void)out; return seL4_ARM_Page_Unmap(a[0]); }
W c_page_invalidate(const W *a, W *out) { (void)out; return seL4_ARM_Page_Invalidate_Data(a[0], a[1], a[2]); }
W c_page_clean_invalidate(const W *a, W *out) { (void)out; return seL4_ARM_Page_CleanInvalidate_Data(a[0], a[1], a[2]); }
W c_page_unify(const W *a, W *out) { (void)out; return seL4_ARM_Page_Unify_Instruction(a[0], a[1], a[2]); }
W c_page_address(const W *a, W *out) {
  seL4_ARM_Page_GetAddress_t r = seL4_ARM_Page_GetAddress(a[0]);
  out[0] = r.error ? 0 : r.paddr;
  return r.error;
}
W c_page_table_map(const W *a, W *out) { (void)out; return seL4_ARM_PageTable_Map(a[0], a[1], a[2], seL4_ARM_Default_VMAttributes); }
W c_page_table_unmap(const W *a, W *out) { (void)out; return seL4_ARM_PageTable_Unmap(a[0]); }
W c_asid_assign(const W *a, W *out) { (void)out; return seL4_ARM_ASIDPool_Assign(a[0], a[1]); }
W c_tcb_configure(const W *a, W *out) { (void)out; return seL4_TCB_Configure(a[0], a[1], a[2], a[3], a[4], 0, a[5], a[6]); }
W c_tcb_write_registers(const W *a, W *out) {
  (void)out;
  return seL4_TCB_WriteRegisters(a[0], a[1] & 1, 0, sizeof(seL4_UserContext) / sizeof(W), (seL4_UserContext *)(a + 2));
}
W c_tcb_set_priority(const W *a, W *out) { (void)out; return seL4_TCB_SetPriority(a[0], a[1], a[2]); }
W c_tcb_set_max_priority(const W *a, W *out) { (void)out; return seL4_TCB_SetMCPriority(a[0], a[1], a[2]); }
W c_tcb_set_affinity(const W *a, W *out) {
  (void)a; (void)out;
#ifdef CONFIG_ENABLE_SMP_SUPPORT
  return seL4_TCB_SetAffinity(a[0], a[1]);
#else
  return 0;
#endif
}
W c_tcb_bind_notification(const W *a, W *out) { (void)out; return seL4_TCB_BindNotification(a[0], a[1]); }
W c_tcb_unbind_notification(const W *a, W *out) { (void)out; return seL4_TCB_UnbindNotification(a[0]); }
W c_tcb_suspend(const W *a, W *out) { (void)out; return seL4_TCB_Suspend(a[0]); }
W c_tcb_resume(const W *a, W *out) { (void)out; return seL4_TCB_Resume(a[0]); }
W c_tcb_set_flags(const W *a, W *out) {
  seL4_TCB_SetFlags_t r = seL4_TCB_SetFlags(a[0], a[1], a[2]);
  out[0] = r.error ? 0 : r.flags;
  return r.error;
}
W c_irq_handler(const W *a, W *out) { (void)out; return seL4_IRQControl_Get(a[0], a[1], a[2], a[3], a[4]); }
W c_irq_handler_trigger(const W *a, W *out) {
  (void)out;
#ifdef CONFIG_ENABLE_SMP_SUPPORT
  return seL4_IRQControl_GetTriggerCore(a[0], a[1], a[2], a[3], a[4], a[5], a[6]);
#else
  return seL4_IRQControl_GetTrigger(a[0], a[1], a[2], a[3], a[4], a[5]);
#endif
}
W c_smc(const W *a, W *out) {
  seL4_ARM_SMCContext r;
  W error = seL4_ARM_SMC_Call(a[0], (seL4_ARM_SMCContext *)(a + 1), &r);
  out[0] = r.x0; out[1] = r.x1; out[2] = r.x2; out[3] = r.x3; out[4] = r.x4 ^ r.x5; out[5] = r.x6 ^ r.x7;
  return error;
}
W c_irq_ack(const W *a, W *out) { (void)out; return seL4_IRQHandler_Ack(a[0]); }
W c_irq_set_notification(const W *a, W *out) { (void)out; return seL4_IRQHandler_SetNotification(a[0], a[1]); }
W c_cnode_guard(W bits) { return seL4_CNode_CapData_new(0, seL4_WordBits - bits).words[0]; }
