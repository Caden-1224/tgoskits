# ESP32-P4 ArceOS 实时 I/O 控制台

## P4 累计验收镜像

从干净工作树的仓库根运行 `scripts/p4/build-cumulative.sh`。它构建
`target/p4/cumulative-smp/p4-cumulative-smp.bin`（ESP32-P4 v3.x、ROM 直启、CPU0＋CPU1、
RV32IMAC/ILP32、32 档 RT 优先级），并输出 SHA-256。`--smp` 等价于默认配置。

确认板型、串口、备份和烧录授权后，按[平台说明](../../../platforms/axplat-esp32p4/README.md)
用 `espflash write-bin` 把上述 `.bin` 写到 `0x0`。只刷一次；串口验收用同一镜像。
用 `espflash read-flash` 从 `0x0` 按扇区向上取整读回，截取镜像长度后核对 SHA-256。
若串口无法稳定读回整段，也可用 `espflash checksum-md5` 核对板上同一地址和长度的内容，
记录板上与本机 MD5，并仍用构建文件的 SHA-256 标识交付镜像。

```bash
powershell.exe -NoProfile -ExecutionPolicy Bypass \
  -File "$(wslpath -w "$PWD/scripts/p4/uart-check.ps1")" \
  -Port COM5 -BootTimeoutSeconds 180 -MaxBoundaryRequests 2500 > cumulative-serial.log
scripts/p4/check-cumulative.sh cumulative-serial.log
```

第一条命令复位、采集启动日志并验证交互（必须退出成功并输出 `P4_UART_OK`）；
第二条命令离线检查该日志，不能代替第一条。镜像先执行 [CLIC 两源嵌套与阈值对照](../../../platforms/axplat-esp32p4/CLIC-NESTED-PROBE.md)，再恢复 ArceOS 的陷阱入口，不为运行时驱动开启嵌套。其后依次验证双核在线、双向 IPI、跨核原子累加、屏蔽目标核定时器 IRQ 时的双向 FIFO 抢占、[静态任务池](#静态任务池)，以及原有 FIFO/定时器、NOHZ/RR/提前通知、
[软件定时器](#软件定时器)、任务上下文 Queue/Semaphore/EventGroup/TaskNotification、紧凑优先级、常规性能和唤醒剖析，
最后进入 UART。`#50` 后默认镜像的 RX 由 UART0 中断经平台 IRQ → `ax_runtime` 有界缓冲 → 任务唤醒处理；平台控制台 READY 标记 `transport=uart0-rx-irq`，仅当 `take_input()` 失败时回退 2/5 ms 轮询并标记 `P4_UART_FALLBACK mode=polling`。10 ms 采样周期、15 ms 门槛、空闲与回显各取 100 个样本；快速镜像跳过独立 ticker，保留 FreeRTOS blinky 任务。用构建配置、镜像哈希和原始日志记录验收；中断路径、溢出恢复和边界见[#50 记录](../../../project/evidence/p4-bsp/50/concurrency.md)。

仅回归 CPU0 时，用 `scripts/p4/build-cumulative.sh --single-core` 生成
`target/p4/cumulative/p4-cumulative.bin`，用 `scripts/p4/check-cumulative.sh --single-core cumulative-serial.log`
检查。请求窗口未收满时可提高 `-MaxBoundaryRequests`，不会改变板端采样数或门槛。

### 静态任务池

双核累计镜像同时支持 `ax_runtime::thread::spawn_static` 和普通任务创建。前者只接受固定亲和性的 FIFO 内核任务，栈为 5120 B、16 B 对齐。一个 8192 B 静态槽容纳该栈、运行时上下文、任务名和调度对象，包含内嵌的 `TaskNotification` 等待状态；不支持分页、内核 TLS 或故障注入配置。槽被占用返回 `ThreadBusy`；槽内空间不足返回 `NoMemory`，不回退到堆。仍受共享调度槽位容量限制：为静态槽腾出 L2 RAM，双核累计配置的共享上限为 12（含内核线程）；显式单核保留 32。

创建只在未发布的内核构造阶段把本核分配重定向到槽；任务发布和运行恢复普通分配规则。槽按地址接收归还，等待运行时释放栈和上下文、调度器释放对象，以及跨核唤醒和强弱引用全部结束；单独的 `Exited` 或 `join` 不代表槽空闲。启动、普通任务、日志、会阻塞的 `join`、会分配的同步 API 和任务体主动申请的内存不在无堆承诺内。较小的静态任务栈也不能替换普通任务的默认栈。

`P4_STATIC_POOL_OK` 先验证构造中途耗尽会回滚，再要求 CPU1 上的任务确实阻塞、由 CPU0 通知唤醒。退场后分别持有待处理的唤醒批次或弱句柄，确认都不能让槽提前重用。清理后复用同一对齐的池内栈地址；耗尽回滚及两次生命周期内 TLSF 的堆分配尝试和释放均为零。探针先用 Rust 全局分配器、TLSF 字节和页入口验证计数有效；审计期间不运行其他应用分配负载，计数包含两个核和回收线程。串口记录剩余堆，链接 map 记录静态区占用。显式单核镜像不启用此阶段。

### 软件定时器

累计镜像在 `P4_SCHED_OK` 之后复用 #38 的 `SoftwareTimer`，验收单次、周期、`stop`、`reset` 弃用旧截止时间，以及最后一个句柄析构后已武装定时器仍会触发。串口逐项输出 `P4_TIMER_ONESHOT`、`P4_TIMER_PERIODIC`、`P4_TIMER_RESET`、`P4_TIMER_DROP`、`P4_TIMER_STOP_RUNNING` 和 `P4_TIMER_CROSS`，最后输出 `P4_TIMER_OK`。回调探针将当前线程 ID 与本核注册的 `ktimers` 服务线程 ID 比对，并检查 FIFO-1 和非硬中断上下文。双核还要求 CPU1 的 FIFO 线程注册的定时器在 `ktimers/1` 上回调；显式单核输出 `P4_TIMER_CROSS_SKIPPED cpus=1`。`stop` 和 `reset` 都用 `EventGroup` 握手，在首个回调返回前改变定时器状态；静默窗口仅用于检测意外的额外触发。

`P4_PROBE=timer` 可单独构建、烧录和检查定时器探针，便于开发排障；默认沿用累计镜像的 32 档紧凑 RT 优先级表。紧凑 RV32 的显式单核与双核使用相同的 16 项工作批次上限，以限制调度路径上的栈占用；任务容量和栈大小不变。独立镜像不替代双核累计验收。#46 的原始日志、镜像哈希和失败对照在本地 `project/evidence/p4-timer/`（`project/` 不提交）。

### 可选：双核 RV32F 硬浮点

`scripts/p4/build-cumulative.sh --hard-float` 生成
`target/p4/cumulative-smp-rv32f/p4-cumulative-smp-rv32f.bin`（RV32IMAFC/ILP32F）。
按相同的流程烧录、采集，然后用 `scripts/p4/check-cumulative.sh --hard-float cumulative-serial.log`
离线验收。它还要求 CPU0、CPU1 分别在主动让出和定时器抢占后通过 FP 状态隔离检查。
可用 `readelf -h` 检查同一构建的 ELF 标志为 `single-float ABI`，或用
`scripts/riscv32/check-qemu-rv32f.sh` 在 QEMU 单核上运行相同探针。硬浮点镜像不替换默认软浮点镜像。

裸机 CLIC/固定 1 kHz ISR/定时器寄存器探针不能在此运行时原样运行，
仍走独立配置。此镜像验证 ArceOS 的定时唤醒、节拍恢复和抢占，不用其 tick 计数代替裸机时序；
累计时延样本也不替代 #41 的受控 A/B。

### FreeRTOS C ABI（#47）

默认软浮点累计构建在 `P4_WAKE_PROFILE_OK` 与 UART 阶段之间启用 `p4-freertos`；普通 Rust 应用仍默认关闭 shim，硬浮点变体未启用该阶段。复用 #39 的未修改 `main_blinky.c`，另跑边界、mutex 计数 100、实际核 ID 和有限范围栈水位下界。独立 CPU0 可通过 `P4_PROBE=freertos scripts/p4/hello.sh {build|flash|monitor|check}` 开发（后三个命令指定 COM5）；这不替代完整双核累计签收。

## 串口交互

115200 波特，UTF-8，每行最多 128 字节（不含 LF 或 CRLF）。默认镜像等 `P4_UART_READY` 和 `UART_SCHED mode=idle` 后再发送 `help` 或 `echo <文本>`，收到回复后再发下一条。`reply_us` 从读到换行的那批数据开始计时，到提交首字节为止，不是 PC 往返延迟。请求窗口仅统计回显期间的周期唤醒。

`scripts/p4/build-cumulative.sh --demo` 构建交互演示版，仍执行启动自检。等 `Serial console ready` 后输入 `help`，可用 `status`、`freertos`、`watch 5`、`timer 3`、`stop`、`timing` 等命令。该版本不输出完整验收记录，不能替代默认镜像。

`scripts/p4/build-cumulative.sh --fast-demo`（#49）构建快速交互镜像：启动后直接进入控制台，跳过累计自检和 FreeRTOS 累计探针，保留 C blinky 的队列收发。串口先输出 `P4_BOOT_PHASE`，`status` 对未跑项显示 `NOT RUN`，`watch`、`timer <秒>`、`stop` 仍实际执行。它只用于启动到首次 `help` 的对照，**不能用于累计验收或签收**；完整冷启动步骤、镜像哈希和边界见[#49 记录](../../../project/evidence/p4-bsp/49/functional.md)。


## 单板实时性对照模式（#51，待签收）

`scripts/p4/build-cumulative.sh --uart-bench-irq` 与 `--uart-bench-poll` 在 `p4-fast-demo` 基础上分别构建中断/轮询 bench 镜像：不跑累计自检或 blinky，保留固定在 CPU0、优先级 1 的 UART 任务和同核同优先级观测任务；每组 10 ms 绝对周期、1000 个释放点，样本只存静态内存，收到 `bench report` 后输出 `P4_BENCH_REPORT` / `P4_BENCH_RX`。轮询模式每 2 ms 读 UART0 并用平台溢出探针报告 `RxItem::Overrun`；中断模式复用 `take_input()`。主机脚本 `scripts/p4/uart-bench-check.ps1` 回放空闲、450 条 20 ms 匀速编号命令、400 条单次突发 + 20 条顺序恢复，并单独输出主机往返（不是 IRQ 时延）和超时计数。结果、边界、#49 启动对照及 #23/#41 链接见 [#51 记录](../../../project/evidence/p4-bsp/51/performance.md)。该模式只测 UART0+SYSTIMER，不替代默认累计镜像或其他外设验收；构建入口见 `scripts/p4/build-cumulative.sh` 与 `scripts/p4/uart-bench-check.ps1`。

## 干净复现与五分钟演示（#53，待签收）

从交付提交 `a3842ba0ea09b3e76d4288189798c3512fd8cc1c` 新建 checkout 的宿主/QEMU 回归、六镜像哈希、默认/单核/硬浮点与快速镜像实板日志、#51 poll/IRQ 复验和失败边界见 [复现记录](../../../project/evidence/p4-bsp/53/reproduction/README.md)。五分钟演示材料为 [PPT](../../../project/demo/p4-io-demo.pptx)、[视频](../../../project/demo/p4-io-demo.mp4) 和 [演示操作说明](../../../project/demo/README.md)；视频与 PPT 是明确标注的原始日志回放，不是现场录屏，不替代累计验收或人工签收。快速/bench 镜像不替代默认累计镜像验收，人工签收与 #33/#55/#60 边界仍单列。
