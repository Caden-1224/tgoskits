/* Keep the patterns live in hardware across real scheduler handoffs. No Rust
 * call occurs between loading and capturing the async (timer) register image.
 * This C-ABI function restores its own callee-saved state before returning.
 */
.section .text.fp_round, "ax"
.balign 4
.global fp_initial_saved
fp_initial_saved:
    li a0, 0
    .irp reg, fs0,fs1,fs2,fs3,fs4,fs5,fs6,fs7,fs8,fs9,fs10,fs11
        fmv.x.w t0, \reg
        or a0, a0, t0
    .endr
    ret

.balign 4
.global fp_round
fp_round:
    addi sp, sp, -80
    .set probe_slot, 0
    .irp reg, fs0,fs1,fs2,fs3,fs4,fs5,fs6,fs7,fs8,fs9,fs10,fs11
        fsw \reg, probe_slot(sp)
        .set probe_slot, probe_slot + 4
    .endr
    frcsr t0
    sw t0, 48(sp)
    sw ra, 52(sp)
    sw s0, 56(sp)
    sw s1, 60(sp)
    sw s2, 64(sp)
    sw s3, 68(sp)
    sw s4, 72(sp)
    sw s5, 76(sp)
    mv s0, a1
    mv s1, a2
    mv s2, a3
    mv s3, a4
    mv s4, a5
    li s5, 0

    .set probe_slot, 0
    .irp reg, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
        flw f\reg, probe_slot(a0)
        .set probe_slot, probe_slot + 4
    .endr
    lw t0, 128(a0)
    fscsr t0
    amoswap.w.rl zero, s3, (s1)
1:
    lw t0, 0(s2)
    bgeu t0, s3, 3f
    li s5, 1
    beqz s4, 1b
    call {yield_now}
    j 1b
3:
    fence r, rw
    beqz s4, 4f
    /* Also exercise the voluntary path when the other peer got here first. */
    call {yield_now}
4:
    .set probe_slot, 0
    .irp reg, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
        fsw f\reg, probe_slot(s0)
        .set probe_slot, probe_slot + 4
    .endr
    frcsr t0
    sw t0, 128(s0)

    .set probe_slot, 0
    .irp reg, fs0,fs1,fs2,fs3,fs4,fs5,fs6,fs7,fs8,fs9,fs10,fs11
        flw \reg, probe_slot(sp)
        .set probe_slot, probe_slot + 4
    .endr
    lw t0, 48(sp)
    fscsr t0
    mv a0, s5
    lw ra, 52(sp)
    lw s0, 56(sp)
    lw s1, 60(sp)
    lw s2, 64(sp)
    lw s3, 68(sp)
    lw s4, 72(sp)
    lw s5, 76(sp)
    addi sp, sp, 80
    ret
