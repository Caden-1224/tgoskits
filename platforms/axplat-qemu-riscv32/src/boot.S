/*
 * First entry point for QEMU virt RV32 in M-mode.
 *
 * QEMU loads the ELF at 0x8000_0000 and enters at _head with:
 *   a0 = hart id
 *   a1 = device-tree blob physical address
 *
 * The boot stack lives in .bss, so clear .bss before installing sp. The BSS
 * range is page aligned by axplat.x; the loop only needs caller-saved
 * registers (s0/s1 preserve the QEMU arguments across the clearing loop).
 */

.section .head.text, "ax"
.global _head
.global _start
.balign 4
_head:
_start:
    mv      s0, a0
    mv      s1, a1

    # The image is a PIE, so all symbol addresses go through the GOT until
    # relocations run. Clear BSS with PC-relative addresses first: the GOT
    # itself lives in BSS and would otherwise wipe the relocated entries.
    lla     t0, __bss_start
    lla     t1, __bss_stop
    li      t2, 0
1:
    bgeu    t0, t1, 2f
    sw      t2, 0(t0)
    addi    t0, t0, 4
    j       1b
2:
    # Apply the static R_RISCV_RELATIVE relocations:
    #   *(base + r_offset) = base + r_addend
    # Only that relocation type is emitted by this link; fail closed on any
    # other type instead of entering Rust with a half-relocated image.
    lla     s2, _head
    li      s3, 0x80000000      # keep in sync with axplat.x VM_LOAD_ADDRESS
    sub     s2, s2, s3          # s2 = load bias
    lla     s4, __rela_start
    lla     s5, __rela_end
3:
    bgeu    s4, s5, 4f
    lw      t0, 0(s4)           # r_offset
    lw      t1, 4(s4)           # r_info
    lw      t2, 8(s4)           # r_addend
    andi    t3, t1, 0xff
    li      t4, 3               # R_RISCV_RELATIVE
    bne     t3, t4, 5f
    add     t0, t0, s2
    add     t2, t2, s2
    sw      t2, 0(t0)
    addi    s4, s4, 12
    j       3b
4:
    lla     sp, __cpu0_stack_top

    .if {fp_enabled}
    li      t0, 0x6000
    csrs    mstatus, t0
    csrwi   fcsr, 0
    .endif
    mv      a0, s0
    mv      a1, s1
    call    {rust_entry}

5:
    # Unknown relocation type: emit '!' to the NS16550 THR and halt instead
    # of entering Rust with a half-relocated image.
    li      t0, 0x10000000
    li      t1, 0x21
    sb      t1, 0(t0)
6:
    j       6b
