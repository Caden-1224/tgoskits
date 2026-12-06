# FreeRTOS C ABI 兼容层

`freertos-shim` 是可选组件，用 ArceOS 的 `ax-task` 原语实现 FreeRTOS C ABI 的一个小子集，用于运行上游 C 生态的示例和测试，不替代 ArceOS 的 Rust 同步原语，也不试图成为完整的 FreeRTOS 内核。关闭该组件时，现有 `ax-task` 与 `axstd` 接口不受影响；它没有默认启用特性。

## 上游来源与验证范围

验证对象是 FreeRTOS 官方 `FreeRTOS/Demo/RISC-V-Qemu-virt_GCC/main_blinky.c`，来源固定为 FreeRTOS 仓库提交 `121fbe295be0050ddcb86326e3df574ae7646819`（文件头标注 `FreeRTOS V202212.00`）。该文件按字节原样放在 `apps/arceos/qemu-rv32-freertos/demo/`，只通过新增头文件和编译配置完成移植，没有改动 demo 的 include、源码或配置行；来源记录见同目录的 `PROVENANCE.md`。

`main_blinky` 覆盖两个任务、周期唤醒和队列发送/接收。互斥量与非法输入/超时边界由同应用的 `c/freertos_probe.c` 覆盖。两者都在 QEMU RV32 `virt` 单核上运行，不能外推为板卡验证。

## 已实现的 ABI 子集

- 任务：`xTaskCreate`、`vTaskDelay`、`vTaskDelayUntil`、`xTaskGetTickCount`、`xTaskGetCurrentTaskHandle`、`pcTaskGetName`、`vTaskStartScheduler`。
- 队列：`xQueueCreate`、`xQueueSend`、`xQueueReceive`、`uxQueueMessagesWaiting`。
- 互斥量：`xSemaphoreCreateMutex`、`xSemaphoreTake`、`xSemaphoreGive`。
- 类型与返回值：`TickType_t` 为 `u32`，`BaseType_t` 为 `i32`；`pdPASS`/`pdTRUE` 为 `1`，`pdFAIL`/`pdFALSE` 为 `0`，`errQUEUE_FULL`/`errQUEUE_EMPTY` 为 `0`。

未实现的 FreeRTOS 接口（删除、递归互斥量、计数信号量、事件组、软件定时器、ISR 版本 API、`xQueuePeek` 等）保持未导出，调用会在链接期失败，而不是悄悄给出不同语义。

## 时间与调度语义

- 1 tick 固定为 1 ms，`configTICK_RATE_HZ = 1000`，`pdMS_TO_TICKS(ms) = ms`。`vTaskDelay(n)` 至少睡眠 `n` 毫秒；`vTaskDelayUntil` 以调用方传入的上一唤醒 tick 为基准推进，落后时不补发错过的周期。
- `portMAX_DELAY` 对互斥量和队列表示无限等待；对 `vTaskDelay` 按 `u32::MAX` 毫秒处理，实际会等到计时上限，不应作为“永久睡眠”使用。
- FreeRTOS 优先级 `1..=7` 映射到 ArceOS FIFO 实时优先级，`0` 使用默认 fair 策略。任务创建按数值从低到高执行（先建 `Rx` 再建 `Tx`），由 ArceOS 调度器决定实际运行顺序，不复刻 FreeRTOS 的 tick 调度器。
- `vTaskStartScheduler` 在 shim 中不接管 CPU：所有任务已由 `xTaskCreate` 创建，该函数直接返回，由调用方决定运行多久。移植代码不应依赖“调度器永不返回”的 FreeRTOS 假设。
- 当前只支持任务上下文。队列和互斥量接口在任务上下文中可阻塞；没有 ISR 版本导出，硬中断中调用会违反契约。单核 QEMU 验证不证明 SMP 或硬实时上界。

## 句柄、内存与栈

- `TaskHandle_t`、`QueueHandle_t`、`SemaphoreHandle_t` 都是指向 Rust `Arc`/堆对象的不透明指针。创建成功即分配；当前子集没有删除 API，句柄在进程生命周期内保持有效并有意泄漏，避免 C 侧悬垂指针。任务函数返回后，任务记录仍保留，名称可继续查询。
- 队列是独立的定长字节队列，不是对 `ax_task::sync::Queue` 的包装。它支持多生产者/多消费者任务并发（内部用信号量做空/满同步），每次发送和接收复制 `item_size` 个字节；当前不提供 ISR 安全版本，也不承诺 FreeRTOS 的队列集、注册或 peek 语义。
- `xQueueCreate` 拒绝长度为 0、项大小为 0、超过 1024 项或单项超过 4096 字节的请求，失败返回 `NULL`。`xTaskCreate` 拒绝空入口、0 栈深、优先级大于等于 8；名称无效或含内嵌 NUL 时返回 `pdFAIL`。
- `usStackDepth` 按 FreeRTOS 的 4 字节字解释，但 Rust 任务入口和 shim 自身需要更多栈，因此实际分配下限为 64 KiB，上限 1 MiB。上游 demo 的 `configMINIMAL_STACK_SIZE * 2`（8 KiB）会被提升到 64 KiB。这个下限是 ABI 语义差异，已在移植说明中记录。
- 互斥量是非递归、无所有者继承的二值信号量；`xSemaphoreGive` 只有当前持有者能成功，其他任务返回 `pdFALSE`。不实现 FreeRTOS 的优先级继承和递归计数，因此不能把依赖这些行为的 FreeRTOS 代码直接视为等价。

## 验证

```sh
# 只构建默认 Rust 路径，不编译 C demo
cargo build -p qemu-rv32-freertos --target riscv32imac-unknown-none-elf

# 编译并运行上游 demo、互斥量探针和边界探针
./scripts/riscv32/check-qemu-rv32-freertos.sh
```

通过标准输出包含：

```text
FREERTOS_BOUNDARY_OK
FREERTOS_MUTEX_OK count=100
Hello FreeRTOS!
0: Tx: Transfer1
0: Rx: Blink1
0: Tx: Transfer2
0: Rx: Blink2
QEMU_RV32_FREERTOS_OK
```

边界探针覆盖空队列/空互斥量/空任务、长度或项大小为 0、优先级越界、队列满和队列空的 0 tick 与有限 tick 等待、非持有者释放互斥量以及互斥量有限超时。`main_blinky` 的两次发送/接收证明任务、1 秒周期延迟和队列消息交换可运行。该证据只覆盖 QEMU RV32 单核、任务上下文和本子集导出的符号。
