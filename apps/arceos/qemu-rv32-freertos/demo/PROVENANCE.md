# FreeRTOS demo 来源记录

- 上游仓库：https://github.com/FreeRTOS/FreeRTOS
- 固定提交：`121fbe295be0050ddcb86326e3df574ae7646819`
  （该文件的最后变更时间：2024-01-02）
- 源路径：`FreeRTOS/Demo/RISC-V-Qemu-virt_GCC/main_blinky.c`
- 原始链接：https://raw.githubusercontent.com/FreeRTOS/FreeRTOS/121fbe295be0050ddcb86326e3df574ae7646819/FreeRTOS/Demo/RISC-V-Qemu-virt_GCC/main_blinky.c
- 文件头版本：`FreeRTOS V202212.00`

`demo/main_blinky.c` 与上述固定提交中的文件逐字节一致，demo 内部的
include、源码和配置行均未改动。移植由以下部分组成：

- `components/freertos-shim/include/` 提供 `FreeRTOS.h`、`task.h`、`queue.h`、
  `semaphore.h`、`projdefs.h`、`portmacro.h`、`FreeRTOSConfig.h`，以及精简的
  `stdio.h`、`riscv-virt.h`、`ns16550.h` 声明。
- `c/freertos_support.c` 提供 QEMU NS16550 的 `vSendString`、`xGetCoreID` 和
  最小 `sprintf`。
- `build.rs` 提供 `riscv32imac-unknown-none-elf` 的交叉编译参数。
