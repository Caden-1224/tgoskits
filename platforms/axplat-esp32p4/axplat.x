OUTPUT_ARCH(riscv)
ENTRY(_idf_start)

/* ESP-IDF: components/esp_system/ld/esp32p4/memory.ld.in and
 * components/bootloader/subproject/main/ld/esp32p4/bootloader.memory.ld.in.
 * Use only L2 RAM below the ROM buffers with either boot chain. The v3
 * origin also leaves room for the largest (512 KiB) L2 cache partition. */
MEMORY {
    FLASH_DESC (r) : ORIGIN = 0x40000020, LENGTH = 256
    FLASH_ENTRY (rx) : ORIGIN = 0x40010020, LENGTH = 4K
    L2MEM (rwx) : ORIGIN = DEFINED(__p4_legacy) ? 0x4ff00000 : 0x4ff80000, LENGTH = 0x296b0
    /* ESP-IDF: components/soc/esp32p4/include/soc/soc.h (SPM and APB). */
    TCM (rwx) : ORIGIN = 0x30100000, LENGTH = 8K
    HP_MMIO (rw) : ORIGIN = 0x50000000, LENGTH = 1M
    LP_MMIO (rw) : ORIGIN = 0x50110000, LENGTH = 128K
}

PHDRS {
    desc PT_LOAD FLAGS(4);
    entry PT_LOAD FLAGS(5);
    text PT_LOAD FLAGS(5);
    data PT_LOAD FLAGS(6);
}

SECTIONS {
    /* esp_app_desc_t as required by espflash and the IDF app image format.
     * Not copied by the ROM direct wrapper. */
    .flash.appdesc : {
        LONG(0xabcd5432);
        . += 174;
        SHORT(0xffff); /* max_efuse_blk_rev_full at offset 178 */
        . += 76;
    } > FLASH_DESC :desc

    /* ESP-IDF bootloader_utility.c requires two mapped segments on P4.
     * Enter through the second mapping, then use the shared RAM startup. */
    .flash.entry : { KEEP(*(.flash.entry)) } > FLASH_ENTRY :entry

    .text : {
        KEEP(*(.text.boot))
        *(.text .text.*)
    } > L2MEM :text
    .rodata : ALIGN(4) {
        *(.rodata .rodata.* .srodata .srodata.*)
        /* The direct loader copies whole words, even when .data is empty. */
        . = ALIGN(4);
    } > L2MEM :text
    .data : ALIGN(4) {
        *(.data .data.* .sdata .sdata.*)
        . = ALIGN(4);
    } > L2MEM :data
    .bss (NOLOAD) : ALIGN(4) {
        __bss_start = .;
        *(.bss .bss.* .sbss .sbss.* COMMON)
        . = ALIGN(4);
        __bss_end = .;
    } > L2MEM :data
    .stack (NOLOAD) : ALIGN(16) {
        . += 16K;
        __stack_top = .;
    } > L2MEM :NONE
    .heap (NOLOAD) : ALIGN(16) {
        __heap_start = .;
        . = ORIGIN(L2MEM) + LENGTH(L2MEM);
        __heap_end = .;
    } > L2MEM :NONE
}

ASSERT(_start == ORIGIN(L2MEM), "the direct payload must begin at _start")
ASSERT(SIZEOF(.flash.appdesc) == 256, "invalid ESP-IDF app descriptor size")
