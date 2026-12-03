/*
 * Linker script for the QEMU RISC-V virt platform in bare M-mode.
 *
 * The image is loaded at 0x8000_0000 (the start of QEMU virt RAM) and runs
 * with identity physical/virtual addresses. axruntime includes this file from
 * its final linker script; standalone platform examples link it directly.
 */

PROVIDE(PAGE_SIZE = 0x1000);
PROVIDE(STACK_SIZE = 64K);
PROVIDE(AX_LINKER_LOAD_OFFSET = 0);

VM_LOAD_ADDRESS = 0x80000000;

OUTPUT_ARCH(riscv)
ENTRY(_head)

SECTIONS
{
    . = VM_LOAD_ADDRESS;

    .head.text : ALIGN(16) {
        KEEP(*(.head.text))
        KEEP(*(.text._head))
    }

    .text : ALIGN(16) {
        _stext = .;
        *(.text .text.*)
        *(.init.text)
        *(.fixup)
        *(.gnu.warning)
        . = ALIGN(16);
        _etext = .;
    }

    .rodata : ALIGN(16) {
        _srodata = .;
        *(.rodata .rodata.*)
        *(.srodata .srodata.*)
        *(.data.rel.ro*)
        . = ALIGN(16);
        _erodata = .;
    }

    /*
     * The freestanding Rust build is linked as a PIE (relocation-model=pic).
     * QEMU loads the image at the linked address, so the boot stub applies
     * the R_RISCV_RELATIVE entries itself before entering Rust. Keep the
     * table in one contiguous section for the 12-byte entry walk.
     */
    .rela.dyn : ALIGN(4) {
        __rela_start = .;
        KEEP(*(.rela.dyn))
        __rela_end = .;
    }

    .data : ALIGN(16) {
        _sdata = .;
        *(.data .data.*)
        *(.sdata .sdata.*)
        *(.init.data)
        . = ALIGN(16);
        _edata = .;
    }

    .percpu.init : ALIGN(8) {
        __PERCPU_INIT_START = .;
        KEEP(*(.percpu.init))
        __PERCPU_INIT_END = .;
    }

    .percpu.align : ALIGN(8) {
        __PERCPU_ALIGN_START = .;
        KEEP(*(.percpu.align))
        __PERCPU_ALIGN_END = .;
        __PERCPU_TEMPLATE_ALIGN_START = .;
        __PERCPU_TEMPLATE_ALIGN_END = . + MAX(64, ALIGNOF(.percpu.template));
    }

    .percpu.template : {
        KEEP(*(.percpu.template.header))
        *(SORT_BY_NAME(.percpu.template.storage*))
        KEEP(*(.percpu.template.end))
    }

    ASSERT(_head == VM_LOAD_ADDRESS,
           "boot.S load-bias constant must match VM_LOAD_ADDRESS")
    ASSERT((__rela_end - __rela_start) % 12 == 0,
           "PIE relocation table must contain 12-byte Elf32_Rela entries")
    ASSERT(__percpu_runtime_end - __percpu_runtime_start >= SIZEOF(.percpu.template),
           "per-CPU runtime area must fit the CPU-area template")

    /* The CPU-local template is optional for the standalone boot slice. */
    ASSERT(!DEFINED(__CPU_LOCAL_AREA_PREFIX) ||
           __CPU_LOCAL_AREA_PREFIX == ADDR(.percpu.template),
           "CPU area prefix must be at template offset zero")
    ASSERT(!DEFINED(__CPU_LOCAL_TEMPLATE_END) ||
           __CPU_LOCAL_TEMPLATE_END + 1 ==
               ADDR(.percpu.template) + SIZEOF(.percpu.template),
           "CPU area end sentinel must follow every template object")

    .bss : ALIGN(16) {
        __bss_start = .;
        *(.sbss .sbss.* .scommon)
        *(.bss .bss.*)
        *(COMMON)

        /*
         * One runtime CPU area for the single boot hart. It lives in BSS so
         * boot clears it; its size is the exact template size rounded up to
         * the template alignment, published before ax-runtime binds the CPU.
         */
        . = ALIGN(MAX(64, ALIGNOF(.percpu.template)));
        __percpu_runtime_start = .;
        . += SIZEOF(.percpu.template);
        . = ALIGN(MAX(64, ALIGNOF(.percpu.template)));
        __percpu_runtime_end = .;

        . = ALIGN(16);
        __cpu0_stack = .;
        . += STACK_SIZE;
        __cpu0_stack_top = .;
    }

    . = ALIGN(PAGE_SIZE);
    __bss_stop = .;
    _end = .;
    __kernel_code_end = .;

    _skernel = VM_LOAD_ADDRESS;
    _ekernel = __kernel_code_end;
    PROVIDE(boot_stack = __cpu0_stack);
    PROVIDE(boot_stack_top = __cpu0_stack_top);

    /DISCARD/ : {
        *(.eh_frame)
        *(.eh_frame_hdr)
        *(.note .note.*)
        *(.comment)
        *(.gnu.attributes)
    }
}
