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
    csrr t0, mcause
    bgez t0, .Lunexpected
    /* CLIC mcause also contains prior privilege and interrupt-level fields. */
    slli t0, t0, 20
    srli t0, t0, 20
    li t1, {timer_irq}
    bne t0, t1, .Lunexpected

    /* Level-triggered: deassert at the peripheral, not at the CLIC pending bit. */
    li t0, {int_clr}
    li t1, {target0}
    sw t1, 0(t0)
    fence iorw, iorw
    lla t0, {entries}
    amoadd.w zero, t1, (t0)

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
