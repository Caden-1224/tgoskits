/* RV32F asynchronous register tail. The integer/CSR frame stays at offset 0.
 * The hard-float ABI allows handlers to use any caller-saved FP register.
 * Preserve all 32 registers and fcsr before calling Rust, then restore them
 * before restoring the interrupted mstatus. FS is enabled on hart entry.
 */
.equ FP_TRAP_BYTES, 144 * {fp_enabled}
.macro save_trap_fp base
    .if {fp_enabled}
    .set fp_slot, \base
    .irp reg, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
        fsw f\reg, fp_slot(sp)
        .set fp_slot, fp_slot + 4
    .endr
    frcsr t0
    sw t0, fp_slot(sp)
    // Run the handler with the default rounding mode and no accrued flags.
    csrwi fcsr, 0
    .endif
.endm
.macro restore_trap_fp base
    .if {fp_enabled}
    .set fp_slot, \base
    .irp reg, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
        flw f\reg, fp_slot(sp)
        .set fp_slot, fp_slot + 4
    .endr
    lw t0, fp_slot(sp)
    fscsr t0
    .endif
.endm
