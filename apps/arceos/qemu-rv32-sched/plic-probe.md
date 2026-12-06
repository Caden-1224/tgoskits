# QEMU RV32 UART RX 外部中断探针

在仓库根目录执行：

```sh
./scripts/riscv32/check-qemu-rv32-plic.sh
./scripts/riscv32/check-all.sh
```

首条命令在单核 `virt -bios none` 上启用可选探针。宿主等串口提示再发送 `A\n`、`B\n`；不会从测试任务写入被测数据。

1. UART RX 已打开、PLIC 源 10 仍屏蔽时发送 `A\n`。任务只查看 UART 的 data-ready 位，不读 RBR。确认 RX 可读、handler 未进入。
2. 解除屏蔽，handler 验证自己处于硬中断且带 trap 快照，读出 `A\n` 后请求屏蔽自身。宿主再发送 `B\n`；确认 UART 有数据而 MEIP 未置位，再解屏蔽，验证上一批已 complete、能再次投递。检查 4 个字节无误、无空 handler 重入、UART 无待收数据且 MEIP 无残留。输入分批交付时每批可由一到两次 IRQ 处理。
3. 继续执行原来的调度检查。轮询 TX 用于打印握手与报告；CLINT 仍单独驱动休眠、优先级唤醒和 RR 时间片。

QEMU 8.2.2 的实测标记：`RV32_PLIC_MASKED_OK entries=0 rx_ready=true` → `RV32_PLIC_OK source=10 entries=2 empty=0 bytes=410a420a` → `QEMU_RV32_SCHED_OK`。默认 RV32 回归 5/5 通过。负对照仅临时去掉探针的 `enable_irq(handle)`，同一入口在收到首批输入后因 `first UART IRQ not delivered` 失败；UART 仍有数据，handler 进入计数仍为 0。

两个 UART 探针合跑见 [Queue 证据](queue-irq-probe.md)：同一次启动完成 PLIC、Queue 和调度检查。此处的 PLIC 单跑入口用于定位控制器失败及执行屏蔽负对照。

另外，临时跳过 UART token 的 complete 写入时，首批仍送达，第二批报 `second UART IRQ not delivered: bytes=0000410a entries=1 rx_ready=true`。两个负对照都已恢复。

这个探针只覆盖 QEMU hart 0 的 M-mode UART RX，不意味着 PLIC 其他外设、S-mode 或 SMP 已验证。
