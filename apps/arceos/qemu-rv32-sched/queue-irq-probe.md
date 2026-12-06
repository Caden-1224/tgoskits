# R-09：真实 UART RX IRQ → Queue 唤醒

在仓库根目录运行 `./scripts/riscv32/check-qemu-rv32-queue-irq.sh`。这一次启动依次验证 [PLIC 源 10](plic-probe.md)、Queue 和原调度样例。探针只在单核 QEMU RV32 `virt -bios none`、M-mode 启用，不使用 CLINT 作为数据源。

1. 消费者调用空队列的 `recv(None)`。协调任务同时观察进入接收阶段、线程状态 `Blocked`、队列为空且无 IRQ 字节，才发出输入提示。宿主收到提示后发送 `A\n`。
2. UART RX handler 检查自己在有 trap 快照的 IRQ 上下文，逐字节调用 `try_send_from_isr`。它只记录计数和结果，不分配、不打印。消费者恢复后按顺序读到 `41 0a`，并报告恢复时至少有一次 ISR 入队完成。消费者没有接收超时，也没有轮询或来自协调任务的唤醒。
3. 消费者停在独立信号量上，宿主再发 `BCD\n`。容量为 2 的队列保留 `42 43`，ISR 得到 `Full(44)`、`Full(0a)`，原元素均被返回。协调任务先验证结果，再释放信号量；同一消费者按序排空队列。最后继续原调度样例。

QEMU 8.2.2 实测摘录：

```text
RV32_QUEUE_IRQ_BLOCKED_INPUT>
RV32_QUEUE_IRQ_WOKE bytes=410a sent_at_resume=2
RV32_QUEUE_IRQ_FULL_INPUT>
RV32_QUEUE_IRQ_OK irq_bytes=6 accepted=4 full=2 returned=440a drained=4243
QEMU_RV32_SCHED_OK
```

负对照：仅在 `components/ax-task/src/sync/queue.rs` 的 `try_send_from_isr` 中把 `self.try_push_notifying(item)` 临时换成 `self.try_push(item)`，运行同一脚本。两个字节确实入队，但消费者未恢复，协调任务报 `ISR did not wake blocked receiver: irq_bytes=2 sent=2 queued=2`，脚本非零退出。实验后恢复通知路径。

R-09 的实测范围为 **QEMU RV32、UART RX 硬中断 → 单个任务、空队列阻塞唤醒和队列满**。不外推到 P4 实板、任务 → ISR 或 SMP；host/loom 仍覆盖并发、关闭/超时及元素所有权的其他情形。
