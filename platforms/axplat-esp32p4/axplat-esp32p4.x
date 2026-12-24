/* ESP32-P4 v3.x ROM direct boot. XIP in the ROM flash mapping; only writable
 * state and the CPU0 stack occupy L2 RAM below the ROM buffers. */
OUTPUT_ARCH(riscv)
ENTRY(_head)
PROVIDE(AX_LINKER_LOAD_OFFSET = 0);
VM_LOAD_ADDRESS = 0x40000000;

MEMORY {
    FLASH (rx) : ORIGIN = 0x40000000, LENGTH = 16M
    /* This L2 bank is RAM only in the supported 128/256 KiB cache layouts. */
    IO_HEAP (rw) : ORIGIN = 0x4ff75000, LENGTH = 32K
    DMA_RAM (rw) : ORIGIN = 0x4ff7d000, LENGTH = 12K
    RAM (rwx) : ORIGIN = 0x4ff80000, LENGTH = 0x296b0
}

SECTIONS {
    .head.text : {
        KEEP(*(.head.text))
    } > FLASH
    /* Leave the ROM's normal-boot header at flash offset 0x2000 invalid. */
    .text ORIGIN(FLASH) + 0x3000 : ALIGN(16) {
        _stext = .;
        *(.text .text.* .init.text .fixup)
        _etext = .;
    } > FLASH
    .rodata : ALIGN(16) {
        _srodata = .;
        *(.rodata .rodata.* .srodata .srodata.* .data.rel.ro*)
        _erodata = .;
    } > FLASH
    .percpu.init : ALIGN(8) {
        __PERCPU_INIT_START = .;
        KEEP(*(.percpu.init))
        __PERCPU_INIT_END = .;
    } > FLASH
    .percpu.align : ALIGN(8) {
        __PERCPU_ALIGN_START = .;
        KEEP(*(.percpu.align))
        __PERCPU_ALIGN_END = .;
        __PERCPU_TEMPLATE_ALIGN_START = .;
        __PERCPU_TEMPLATE_ALIGN_END = . + MAX(64, ALIGNOF(.percpu.template));
    } > FLASH
    .percpu.template : {
        KEEP(*(.percpu.template.header))
        *(SORT_BY_NAME(.percpu.template.storage*))
        KEEP(*(.percpu.template.end))
    } > FLASH
    .data : ALIGN(16) {
        _sdata = .;
        KEEP(*(.p4.secondary))
        *(.data .data.* .sdata .sdata.* .init.data .got .got.*)
        . = ALIGN(4);
        _edata = .;
    } > RAM AT> FLASH
    __data_load = LOADADDR(.data);
    .bss (NOLOAD) : ALIGN(16) {
        __bss_start = .;
        *(.sbss .sbss.* .scommon .bss .bss.* COMMON)
        . = ALIGN(MAX(64, ALIGNOF(.percpu.template)));
        __percpu_runtime_start = .;
        . += SIZEOF(.percpu.template);
        . = ALIGN(MAX(64, ALIGNOF(.percpu.template)));
        __percpu_runtime_end = .;
        . += DEFINED(__p4_smp) ? (__percpu_runtime_end - __percpu_runtime_start) : 0;
        __bss_stop = .;
    } > RAM
    .stack (NOLOAD) : ALIGN(16) {
        __cpu0_stack = .;
        /* Startup plus a scheduler/IRQ-return stack may coexist on CPU0. */
        . += DEFINED(__p4_smp) ? 16K : 32K;
        __cpu0_stack_top = .;
        __cpu1_stack = .;
        . += DEFINED(__p4_smp) ? 8K : 0;
        __cpu1_stack_top = .;
    } > RAM
    __kernel_code_end = ALIGN(__cpu1_stack_top, 4096);
    __heap_limit = (ORIGIN(RAM) + LENGTH(RAM)) & ~4095;
    _end = __kernel_code_end;
    __io_heap_start = ORIGIN(IO_HEAP);
    __io_heap_end = ORIGIN(IO_HEAP) + LENGTH(IO_HEAP);
    .dma (NOLOAD) : ALIGN(128) {
        *(.dma.p4_gdma)
        *(.dma.p4_sdmmc)
    } > DMA_RAM :NONE
    /DISCARD/ : { *(.eh_frame .eh_frame_hdr .comment .note .note.*) }
}

ASSERT(_head == ORIGIN(FLASH) + 8, "ROM direct boot enters at flash offset 8")
ASSERT(__kernel_code_end + 64K <= __heap_limit, "not enough L2 RAM for the scheduler")
ASSERT(__io_heap_start >= 0x4ff60000 && __io_heap_end <= ORIGIN(DMA_RAM),
       "I/O heap must stay in the optional L2 bank below DMA RAM")
ASSERT(ORIGIN(DMA_RAM) + LENGTH(DMA_RAM) <= ORIGIN(RAM), "GDMA overlaps kernel RAM")
ASSERT(__CPU_LOCAL_AREA_PREFIX == ADDR(.percpu.template), "CPU area prefix is not first")
ASSERT(__CPU_LOCAL_TEMPLATE_END + 1 == ADDR(.percpu.template) + SIZEOF(.percpu.template),
       "CPU area end sentinel must follow every template object")
