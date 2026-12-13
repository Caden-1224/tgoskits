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

## P4 适配（#47）

- `components/freertos-shim/port/p4/freertos_support.c` 通过 Rust console 使用 P4 UART，`xGetCoreID` 读取实际 `mhartid`，不访问 QEMU NS16550；独立和累计镜像均复用原文件，C 与 Rust 均为 RV32IMAC/ILP32、ROM 直启。
- 独立和累计镜像均按 `configMINIMAL_STACK_SIZE=1024` 个 4 B 字编译，原版 blinky 请求 8192 B。P4 实测短任务整段生命周期内的栈写入深度至少为 6608 B，因此 P4 shim 为每个 C 任务分配至少 8192 B 普通堆栈，不占用静态任务池。C 入口内的局部扫描不涵盖全部退出路径。QEMU 默认最小栈仍为 64 KiB。
- `main_blinky.c` SHA-256 `77f9f2f5b8dc0c0bf2b3a977b4c2c96f1eb0ad860e280f6c8175c29b680e9d13`，与引入 P4 适配前一致。水位探针从运行时取得当前任务的普通堆栈范围，只在该范围内、当前 SP 以下读写；结果仍只是 C 任务运行期间的写入下界。
