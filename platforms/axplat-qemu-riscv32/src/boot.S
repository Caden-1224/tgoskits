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

    la      t0, __bss_start
    la      t1, __bss_stop
    li      t2, 0
1:
    bgeu    t0, t1, 2f
    sw      t2, 0(t0)
    addi    t0, t0, 4
    j       1b
2:
    la      sp, __cpu0_stack_top

    mv      a0, s0
    mv      a1, s1
    call    {rust_entry}

3:
    j       3b
