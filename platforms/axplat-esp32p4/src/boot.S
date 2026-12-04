    .section .flash.entry, "ax"
    .option norelax
    .global _idf_start
    .type _idf_start, @function
_idf_start:
    tail _start
    .size _idf_start, . - _idf_start

    .section .text.boot, "ax"
    .global _start
    .type _start, @function
_start:
    csrci mstatus, 8
    csrr t0, mhartid
    bnez t0, .Lpark
    /* The Rust image uses the ilp32f ABI. */
    li t0, (1 << 13)
    csrs mstatus, t0
    lla sp, __stack_top
    lla t0, __bss_start
    lla t1, __bss_end
.Lclear:
    bgeu t0, t1, .Lenter
    sw zero, 0(t0)
    addi t0, t0, 4
    j .Lclear
.Lenter:
    tail p4_main
.Lpark:
    wfi
    j .Lpark
    .size _start, . - _start
