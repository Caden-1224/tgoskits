    .section .text.p4_clic_entry, "ax"
    .option push
    .option norelax
    .balign 64
    .global p4_clic_entry
    .type p4_clic_entry, @function
p4_clic_entry:
    addi sp, sp, -16
    sw t0, 0(sp)
    sw t1, 4(sp)
    sw t2, 8(sp)
    sw t3, 12(sp)
    csrr t2, mcycle
    csrr t0, mcause
    bgez t0, .Lunexpected
    /* CLIC mcause also contains prior privilege and interrupt-level fields. */
    andi t0, t0, 0x3f
    li t1, {timer_irq}
    bne t0, t1, .Lunexpected

    /* Level-triggered: deassert at the peripheral, not at the CLIC pending bit. */
    li t0, {int_clr}
    li t1, {target0}
    sw t1, 0(t0)
    fence iorw, iorw
    lla t0, {entries}
    lw t3, 0(t0)
    li t1, {sample_count}
    bgeu t3, t1, .Lcount
    lla t1, {samples}
    slli t3, t3, 2
    add t1, t1, t3
    sw t2, 0(t1)
.Lcount:
    li t1, 1
    amoadd.w zero, t1, (t0)

    lw t3, 12(sp)
    lw t2, 8(sp)
    lw t1, 4(sp)
    lw t0, 0(sp)
    addi sp, sp, 16
    mret
.Lunexpected:
    csrci mstatus, 8
    wfi
    j .Lunexpected
    .size p4_clic_entry, . - p4_clic_entry
    .option pop
