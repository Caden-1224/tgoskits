# P4 文本意图推理与串口调度探针（票 30–31）

本应用在现有 ESP32-P4 ArceOS 镜像里跑一次完整的板端整数推理，用票 29 导出的
int8 模型逐条比对固定 golden 向量，再在低优先级任务里连续推理，同时观察高优先
级周期任务是否被拖慢。默认仍可单独运行模型探针；累计版复用调度和性能探针。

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
  -File "$(wslpath -w "$PWD/scripts/p4/model-uart-check.ps1")" \
  -Port COM5 -BootTimeoutSeconds 180 -MaxBoundaryRequests 2500 > cumulative-serial.log
scripts/p4/check-cumulative.sh cumulative-serial.log
```

第一条命令复位、采集启动日志并验证交互（必须退出成功并输出 `P4_UART_OK`）；
第二条命令离线检查该日志，不能代替第一条。镜像先执行 [CLIC 两源嵌套与阈值对照](../../../platforms/axplat-esp32p4/CLIC-NESTED-PROBE.md)，再恢复 ArceOS 的陷阱入口，不为运行时驱动开启嵌套。其后依次验证双核在线、双向 IPI、跨核原子累加、屏蔽目标核定时器 IRQ 时的双向 FIFO 抢占、[静态任务池](#静态任务池)，以及原有 FIFO/定时器、NOHZ/RR/提前通知、
[软件定时器](#软件定时器)、任务上下文 Queue/Semaphore/EventGroup/TaskNotification、紧凑优先级、常规性能和唤醒剖析，
最后进入模型与 UART。累计版 UART 空闲轮询为 2 ms；10 ms 采样周期、15 ms 门槛、
样本数和串口协议不变。用构建配置、镜像哈希和原始日志记录验收。

仅回归 CPU0 时，用 `scripts/p4/build-cumulative.sh --single-core` 生成
`target/p4/cumulative/p4-cumulative.bin`，用 `scripts/p4/check-cumulative.sh --single-core cumulative-serial.log`
检查。请求窗口未收满时可提高 `-MaxBoundaryRequests`，不会改变板端采样数或门槛。
单独的模型和调度入口仍用原配置。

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

裸机 CLIC/固定 1 kHz ISR/定时器寄存器探针和 ESP-IDF 摄像头不能在此运行时原样运行，
仍走独立配置。此镜像验证 ArceOS 的定时唤醒、节拍恢复和抢占，不用其 tick 计数代替裸机时序；
累计时延样本也不替代 #41 的受控 A/B。

### FreeRTOS C ABI（#47）

默认软浮点累计构建在 `P4_MODEL_OK` 与 UART 阶段之间启用 `p4-freertos`；普通 Rust 应用仍默认关闭 shim，硬浮点变体未启用该阶段。复用 #39 的未修改 `main_blinky.c`，另跑边界、mutex 计数 100、实际核 ID 和有限范围栈水位下界。独立 CPU0 可通过 `P4_PROBE=freertos scripts/p4/hello.sh {build|flash|monitor|check}` 开发（后三个命令指定 COM5）；这不替代完整双核累计签收。

2026-12-13 实板验证：独立镜像、同一双核累计镜像连续五轮和显式单核累计镜像均通过。双核五轮共完成 1252 个 UART 边界请求，十个调度窗口均零超期。P4 C 任务使用至少 8192 B 的普通堆栈；C 入口报告的栈使用下界不包含完整退出路径。历史 `NoMemory` 和访问故障未在这五轮出现，不能据此判定两者同源。

## 构建与运行

```bash
export ESPFLASH=/mnt/c/Users/Caden/.local/bin/espflash.exe
export LD_LIBRARY_PATH=/home/caden/.local/opt/libclang-14/usr/lib/x86_64-linux-gnu:$LD_LIBRARY_PATH

# 先复跑调度基线，确认当前板子仍输出 P4_SCHED_OK
P4_PROBE=sched scripts/p4/hello.sh build
P4_PROBE=sched scripts/p4/hello.sh flash COM5
P4_PROBE=sched scripts/p4/hello.sh check COM5

# 再构建、烧录并检查模型 demo
P4_PROBE=model scripts/p4/hello.sh build
P4_PROBE=model scripts/p4/hello.sh flash COM5
P4_PROBE=model scripts/p4/hello.sh check COM5

# 单独开发定时器探针（累计镜像仍是主验收）
P4_PROBE=timer FEATURES=smp scripts/p4/hello.sh build
P4_PROBE=timer FEATURES=smp scripts/p4/hello.sh flash COM5
P4_PROBE=timer scripts/p4/hello.sh monitor COM5 > timer-serial.log 2>&1
# 监视至少 180 秒后退出，再检查日志。
P4_PROBE=timer scripts/p4/hello.sh check-log timer-serial.log
```

`check` 只在串口出现且仅出现一次 `P4_MODEL_OK`、72/72 向量一致、100 次推理计时、两阶段各 100 个唤醒样本、超期 0 次、堆可用量不变、且没有 panic/断言失败时返回 0。
完整的验收日志在 `project/evidence/m8/model/p4/`（`project/` 不提交）。

## 板端数据流

1. `include_bytes!("../model/intent_model.bin")` 把 3102 B 模型放进 Flash XIP
   rodata；`include_bytes!("../model/board_vectors.bin")` 放入 3195 B 板端
   golden。两者都不在推理时分配或解析文件。
2. `Model::parse` 校验 `ITM1`、版本、特征数、类别数、最大 n、载荷长度，并把
   权重按原始字节解释为 `i8`，不依赖浮点。
3. `WorkBuffer` 是 `.bss` 中的 668 B 固定缓冲（128 个 `char`，即 128 个 Unicode 标量、1024 位特征位图、
   13 B n-gram 暂存、3 个 int32 分数），推理热路径不做堆分配。
4. 归一化、FNV-1a n-gram、整数点积与主机侧
   `tools/text-intent-model/intent_model.py` 完全一致；主机与板端共用同一份
   golden。
5. 主任务先逐条比对 72 条向量，再启动计时和调度实验。

## 板端 golden 格式

`board_vectors.bin` 由 `python3 tools/text-intent-model/export_board.py` 生成，
小端：

| 偏移 | 类型 | 含义 |
|---|---|---|
| 0 | `u8[4]` | `BGV1` |
| 4 | `u16` | 版本 1 |
| 6 | `u16` | 特征数 1024 |
| 8 | `u8` | 最大 n=3 |
| 9 | `u8` | 类别数 3 |
| 10 | `u16` | 向量数 72 |
| 12 | `u32` | 模型载荷 FNV-1a |
| 16 | `i32` | `unknown_margin` |
| 20 | `u32` | f32 scale 的位模式 |
| 24 | 变长 | 每条：`u16` UTF-8 长度、句子、`u8` 期望类别（unknown=3）、3×`i32` 分数 |

## 实测（`project/evidence/m8/model/p4/model.log`）

- 72/72 条固定向量类别与整数分数逐位一致，打印 `MODEL_PARITY ... failed=0`。
- 8 次预热后的 100 次单次推理：p50 ≈ 0.206 ms，p95 ≈ 0.789 ms，最大
  ≈ 0.798 ms。p50 取排序后第 49/50 个值的平均；计时窗口从 `infer()` 调用前到 `elapsed()` 返回，不含 UART 输出，
  主任务此时阻塞在等待队列上，不再以高优先级轮询，栈采样也不在计时路径中。
- 10 ms 周期高优先级任务，阈值 15 ms：空闲阶段和持续推理阶段各预热 5 次后
  各统计 100 次唤醒。本次空闲最大 13.1 ms、超期 0；持续推理最大 4.3 ms、
  超期 0。`preempted_during_inference=96` 统计的是高优先级任务在 `infer()`
  执行窗口内唤醒的次数；单核 FIFO 下这必然发生抢占，但它不是内核抢占计数器。
- 模型 3102 B、板端 golden 3195 B 位于 Flash；
  工作缓冲 668 B；推理任务 8 KB 栈。两任务都存活时堆最小余量 27428 B；
  任务退出后堆剩余 27780 B、已用 95100 B。
  100 次计时调用前后可用堆均为 38404 B，持续推理阶段前后均为 27428 B，
  热路径没有分配。
- 栈水位用 `sp` 采样：推理任务观测下界 96 B（入口 SP 减最小 SP），周期任务
  为 0（没有更深调用）。平台没有暴露任务栈边界/水位 API，因此这是采样
  下界，不是完整的栈回溯或涂色水位；README 和证据均按“下界”表述。

## 票 31 快照

`SCHED_SNAPSHOT` 是 `#[repr(C)]` 静态结构，字段为固定大小的原子量：两阶段样本数、
最大唤醒延迟、超期数，以及推理窗口内的高优先级唤醒数。实验任务退出后静态量
仍在，UART `probe` 直接从快照读取已有指标，不会重新运行采样实验或解析串口文本。

## 串口交互

连接 ESP32-P4 的 UART0（本板为 COM5，115200 8N1，无流控），用 UTF-8 终端，
发送换行设为 LF 或 CRLF。关闭占用 COM5 的其他程序，复位板子，等到
`P4_UART_READY`。只验证交互可以马上开始；要采集空闲对照，先等
`UART_SCHED mode=idle` 再发送。这两个标记不替代 `P4_MODEL_OK`。

依次整行粘贴以下命令，每条等回复后再发下一条：

```text
help
probe 任务醒来比计划最迟晚了多长时间
probe 跑模型的中途有高优先级任务抢了处理器吗
probe 能帮我订明天的电影票吗
```

- 已知意图返回 `OK intent=wake` 或 `OK intent=preempt`、三个整数分数及对应的
  `SCHED_SNAPSHOT` 指标；有意图但没有快照样本返回 `NO_DATA`；无关句子返回
  `unknown`。分数顺序是 `wake,preempt,other`，可用
  `python3 tools/text-intent-model/reference.py '<短句>'` 核对。
- 行长上限 128 字节，含 `probe ` 前缀、不含换行。空行、空问题、非法 UTF-8、
  未知命令和超长行返回 `ERR`。超长行丢弃到 LF；下一条可正常输入。不支持连续
  流式请求。
- UART 任务只轮询已有的 RX FIFO 字节，空闲时睡眠；推理在任务上下文运行。`reply_us`
  从读完含 LF 的 FIFO 批次到首个回复字节写入 TX FIFO，不含 LF 被轮询发现前的
  等待，也不含整条回复在串口线路上的传输时间。
- `UART_SCHED` 使用 10 ms 周期、15 ms 门槛。各窗口跳过前 5 次计入该窗口的唤醒，
  再统计 100 次。空闲窗口只统计首条输入前的唤醒；请求窗口只统计处理 `probe`
  时的唤醒，不计入等待半行、`help` 或坏行，并另报其中发生在 `infer()` 内的
  `inference_wakes`。窗口可能要连续多条请求才填满。

在 Windows PowerShell 运行 `scripts/p4/model-uart-check.ps1 -Port COM5` 可自动核对
分数、启动快照、128 字节边界、异常恢复及调度门槛。原始实板证据（包括超期记录）
保存在 `project/evidence/m8/model/uart/`，该目录不提交。

## 资源与限制

- 权重 3102 B ≤ 16 KiB；工作缓冲 668 B ≤ 4 KiB；无 PSRAM、无摄像头、无厂商
  AI/DSP、无新框架。
- 板端 golden 与模型 FNV 绑定，换模型必须同时重跑
  `python3 tools/text-intent-model/export_board.py`，否则启动即
  `P4_MODEL_FAILED golden_*`。
- 固定输入实验的单次推理计时不含 UART 输出；主任务用
  `PriorityWaitQueue` 等待计时完成，不参与轮询；时间源为
  `ax_monotonic_time()`（16 MHz，62.5 ns/tick）。
