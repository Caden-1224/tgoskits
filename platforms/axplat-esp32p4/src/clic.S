    .macro clic_handler entry, latch_timer=0
    .section .text.\entry, "ax"
    .option push
    .option norelax
    .balign 64
    .global \entry
    .type \entry, @function
\entry:
    addi sp, sp, -16
    sw t0, 0(sp)
    sw t1, 4(sp)
    sw t2, 8(sp)
    sw t3, 12(sp)
    .if !\latch_timer
    csrr t2, mcycle
    .endif
    csrr t0, mcause
    bgez t0, 9f
    /* CLIC mcause also contains prior privilege and interrupt-level fields. */
    andi t0, t0, 0x3f
    li t1, {timer_irq}
    bne t0, t1, 9f

    .if \latch_timer
    /* Snapshot the same clock used by the one-shot comparator before acknowledging. */
    li t0, {unit0_op}
    li t1, (1 << 30)
    sw t1, 0(t0)
1:  lw t1, 0(t0)
    slli t1, t1, 2   /* UNIT0_VALUE_VALID (bit 29) -> sign bit. */
    bgez t1, 1b
    li t0, {value_lo}
    lw t2, 0(t0)
    .endif

    /* Level-triggered: deassert at the peripheral, not at the CLIC pending bit. */
    li t0, {int_clr}
    li t1, {target0}
    sw t1, 0(t0)
    fence iorw, iorw
    lla t0, {entries}
    lw t3, 0(t0)
    li t1, {sample_count}
    bgeu t3, t1, 2f
    lla t1, {samples}
    slli t3, t3, 2
    add t1, t1, t3
    sw t2, 0(t1)
2:
    li t1, 1
    amoadd.w zero, t1, (t0)

    lw t3, 12(sp)
    lw t2, 8(sp)
    lw t1, 4(sp)
    lw t0, 0(sp)
    addi sp, sp, 16
    mret
9:
    csrci mstatus, 8
    wfi
    j 9b
    .size \entry, . - \entry
    .option pop
    .endm

    clic_handler p4_clic_entry
    clic_handler p4_latency_entry, 1
