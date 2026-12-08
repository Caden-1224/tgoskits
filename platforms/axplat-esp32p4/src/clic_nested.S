    .section .text.p4_clic_nested_entry, "ax"
    .balign 64
    .global p4_clic_nested_entry
p4_clic_nested_entry:
    .equ NESTED_INTEGER_FRAME_SIZE, 80
    // Preserve the caller-saved integer state before calling Rust.
    addi sp, sp, -(NESTED_INTEGER_FRAME_SIZE + FP_TRAP_BYTES)
    sw ra, 0(sp)
    sw t0, 4(sp)
    sw t1, 8(sp)
    sw t2, 12(sp)
    sw t3, 16(sp)
    sw t4, 20(sp)
    sw t5, 24(sp)
    sw t6, 28(sp)
    sw a0, 32(sp)
    sw a1, 36(sp)
    sw a2, 40(sp)
    sw a3, 44(sp)
    sw a4, 48(sp)
    sw a5, 52(sp)
    sw a6, 56(sp)
    sw a7, 60(sp)
    csrr t0, mepc
    csrr a0, mcause
    sw t0, 64(sp)
    sw a0, 68(sp)
    .if {fp_enabled}
    csrr t0, mstatus
    sw t0, 72(sp)
    .endif
    save_trap_fp NESTED_INTEGER_FRAME_SIZE
    call {dispatch}
    restore_trap_fp NESTED_INTEGER_FRAME_SIZE
    .if {fp_enabled}
    lw t0, 72(sp)
    csrw mstatus, t0
    .endif

    // With MIE clear, restore this frame's own return PC and CLIC MPIL,
    // MPIE and MPP. The inner mret restored the low ISR's active MIL but
    // did not restore the low ISR's saved return CSRs.
    lw t0, 64(sp)
    lw t1, 68(sp)
    csrw mepc, t0
    csrw mcause, t1
    lw ra, 0(sp)
    lw t0, 4(sp)
    lw t1, 8(sp)
    lw t2, 12(sp)
    lw t3, 16(sp)
    lw t4, 20(sp)
    lw t5, 24(sp)
    lw t6, 28(sp)
    lw a0, 32(sp)
    lw a1, 36(sp)
    lw a2, 40(sp)
    lw a3, 44(sp)
    lw a4, 48(sp)
    lw a5, 52(sp)
    lw a6, 56(sp)
    lw a7, 60(sp)
    addi sp, sp, NESTED_INTEGER_FRAME_SIZE + FP_TRAP_BYTES
    mret
