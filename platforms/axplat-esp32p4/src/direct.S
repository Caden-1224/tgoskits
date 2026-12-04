    .text
    .option norvc
    .option norelax
    .globl _direct_boot
_direct_boot:
    /* ESP32-P4 TRM: ROM maps the image at 0x40000000 and enters at +8. */
    .word 0xaedb041d, 0xaedb041d
    csrci mstatus, 8
    csrr t0, mhartid
    bnez t0, .Lpark

    /* ESP-IDF esp32p4.rom.eco5.ld: Cache_Set_L2_Cache_Mode(10, 1, 3).
     * Keep the ROM stack until this call returns. */
    li a0, 10
    li a1, 1
    li a2, 3
    li t0, 0x4fc003d4
    jalr ra, t0

    /* Populate L2MEM via its non-cacheable alias (TRM §9.3.1). */
    li a0, entry + 0x40000000
    lla a1, .Lpayload
    li a2, payload_bytes
.Lcopy:
    lw a3, 0(a1)
    sw a3, 0(a0)
    addi a0, a0, 4
    addi a1, a1, 4
    addi a2, a2, -4
    bnez a2, .Lcopy
    fence rw, rw
    fence.i
    li t0, entry
    jr t0
.Lpark:
    wfi
    j .Lpark
    .balign 4
.Lpayload:
