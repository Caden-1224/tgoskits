# FreeRTOS demo provenance

- Upstream repository: https://github.com/FreeRTOS/FreeRTOS
- Commit: `121fbe295be0050ddcb86326e3df574ae7646819`
  (last change to this file, 2024-01-02)
- Source path: `FreeRTOS/Demo/RISC-V-Qemu-virt_GCC/main_blinky.c`
- Raw URL: https://raw.githubusercontent.com/FreeRTOS/FreeRTOS/121fbe295be0050ddcb86326e3df574ae7646819/FreeRTOS/Demo/RISC-V-Qemu-virt_GCC/main_blinky.c
- File header version: `FreeRTOS V202212.00`

`demo/main_blinky.c` is byte-for-byte identical to the pinned upstream file.
No include, source or configuration line inside the demo was changed. The
port is supplied by:

- `components/freertos-shim/include/` for `FreeRTOS.h`, `task.h`, `queue.h`,
  `semaphore.h`, `projdefs.h`, `portmacro.h`, `FreeRTOSConfig.h`, and small
  `stdio.h`/`riscv-virt.h`/`ns16550.h` stubs.
- `c/freertos_support.c` for the QEMU NS16550 `vSendString`, `xGetCoreID` and
  a minimal `sprintf`.
- `build.rs` for the `riscv32imac-unknown-none-elf` compiler flags.
