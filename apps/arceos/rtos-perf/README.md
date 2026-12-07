# ArceOS RTOS 性能基准

从仓库根目录执行。QEMU 虚拟时序与 WSL 宿主负载相关，不能当成板上周期或硬件时延。

```bash
cargo xtask arceos qemu --package rtos-perf --preset qemu-riscv32
```

实板使用 Waveshare ESP32-P4-WIFI6-DEV-KIT v3.x（HP CPU0，ROM 直启），串口 115200 8N1。`flash` **覆盖启动镜像**；先保存当前固件，并确认 `espflash board-info` 显示的是专用测试板。WSL 可通过 `ESPFLASH` 指定 Windows `espflash.exe`。以下示例假定板上原本运行项目的 `sched` 调度镜像，其他固件应按原镜像恢复。

```bash
port=COM5
for probe in rtos-perf irq-latency tick; do
    P4_PROBE="$probe" scripts/p4/hello.sh flash "$port" || break
    P4_PROBE="$probe" scripts/p4/hello.sh check "$port" >"p4-$probe.log" || break
done
# 即使探针失败，也要恢复原镜像并复测。
P4_PROBE=sched scripts/p4/hello.sh flash "$port" &&
P4_PROBE=sched scripts/p4/hello.sh check "$port"
```

## 计时边界

| 指标 | 样本及边界 | 单位与限制 |
| --- | --- | --- |
| `fifo_yield_handoff` | FIFO 10 两任务交替 `yield_now`，先预热 16 对，再测 5,000 对（10,000 次单向交接）；让出前读 `mcycle`，对端运行后立即读 `mcycle` | 包括调度、寄存器切换和打点，不是汇编换栈函数的独占周期 |
| `deadline_to_resume` | 256 次尝试，各设一个 4 ms 后的绝对 deadline；取任务恢复后读时钟减 deadline | ns；包含计时器和调度，不是外部 GPIO 唤醒 |
| `queue_spsc` | 4,096 条 8 字节时间戳，容量 8；同核 FIFO 生产者/消费者，包含阻塞与唤醒；首条发送前到末条接收后算吞吐，每条发送前到 `recv` 返回后算延迟 | msg/s 与 ns；任务 API，不是 ISR fast path 吞吐 |
| `frame_diff_160x120` | 256 次遍历两张只读合成灰度帧（P4 从 XIP Flash 读取），按 5×5 块比较灰度均值；阈值 32，静态输入为 0，32×24 块移动对照应有 30/768 块变化 | `mcycle` 差；不含采集、JPEG、降采样或运动触发调度 |
| `alarm_to_isr_latch` | 独立 P4 裸机镜像，SYSTIMER TARGET0 逐次设置 2 ms 单次 alarm，测 256 次；确认 IRQ 后在 ISR 内锁存同一 UNIT0 | 16 MHz ticks（62.5 ns/tick）；包含软件入口和锁存开销，不是外部信号到第一条指令的纯硬件延迟 |
| `P4_TICK` | 独立 P4 裸机镜像，1 kHz 周期模式，1,001 个 `mcycle` 采样得到 1,000 个区间 | ns；峰峰抖动 = max − min，另输出相对 1 ms 的绝对偏差直方图；不是 ArceOS 负载下的 tick |

`P4_TICK_JITTER_ABS_NS` 的桶不累计，区间依次为 `[0,250]`、`(250,500]`、`(500,1000]`、`(1000,5000]` 和 `(5000,+∞)` ns。`PERF`/`PERF_CLOCK` 在各自计时结束后输出；`p99` 是 nearest-rank（升序第 `ceil(0.99 × n)` 个样本），未扣除打点开销。P4 ArceOS 的周期换算使用同次运行的 100 ms SYSTIMER 校准。QEMU `mcycle` 是模拟值，不做板载频率换算。外部 GPIO 波形本期未测，不是本项目的验收门槛；定时唤醒及 ISR 锁存数据仍不等同于外部物理时延。

## 单核 RV32：缩小固定优先级就绪队列

默认保留 99 个实时优先级。单核 bare-metal RV32 可以在**构建时**用 `AX_TASK_RT_PRIORITY_LEVELS=N` 选择 `1..=99` 个优先级。它缩短的是现有实时就绪队列的数组，不是另一套调度器。撤回配置时取消该环境变量并重新构建。

- FIFO 和 RoundRobin 只接受 `1..=N`（数字越大优先级越高），同级 FIFO 顺序、抢占和 idle 回退不变。本配置不禁用任何策略，也不把越界值降级为其他优先级。Fair、Deadline 和原有策略限制不变，例如非 Deadline 任务用 `thread::set_current_policy` 切入 Deadline 仍返回 `ApiError::OperationNotSupported`。
- 非十进制、空值及超范围配置会在编译时报错；显式配置也不支持非 bare-metal RV32。若启动了多 CPU 拓扑，任务系统初始化返回 `TaskError::InvalidCpuCount`。
- 创建任务或设置策略时，超出配置上限但仍在通用 `1..=99` 范围内的优先级返回 `ApiError::Task(TaskError::InvalidRtPriority(_))`。超出通用范围的值仍在 API 转换时返回 `ApiError::InvalidInput`。改策略失败不改变原策略。
- 任务创建时预分配侵入式就绪节点；入队、出队、同级轮转复用这些节点，不为其分配内存。任务对象、节点和栈在创建时仍使用堆。

对照使用同一单核 QEMU RV32 release 镜像配方，FIFO 交接任务固定为优先级 10、栈 8 KiB。探针先检查优先级边界、同级就绪顺序、无 tick 抢占和 idle，再运行原有基准。`N=1` 时没有更高的优先级，跳过抢占检查；`N<11` 时探针仍运行，跳过需要 FIFO 优先级 11 的基准。

`scripts/riscv32/check-all.sh` 会运行 [`check-qemu-rv32-fixed-sched.sh`](../../../scripts/riscv32/check-qemu-rv32-fixed-sched.sh)，验证 1 和 16 级配置。复现下表的对照：

```bash
for levels in default 32 16; do
    if [ "$levels" = default ]; then
        unset AX_TASK_RT_PRIORITY_LEVELS
    else
        export AX_TASK_RT_PRIORITY_LEVELS="$levels"
    fi
    for run in 1 2 3; do
        cargo xtask arceos qemu --package rtos-perf --preset qemu-riscv32 \
            --config apps/arceos/rtos-perf/fixed-sched-probe.toml || break 2
    done
    llvm-size --format=sysv target/riscv32imac-unknown-none-elf/release/rtos-perf.elf
done
unset AX_TASK_RT_PRIORITY_LEVELS
```

| 实时优先级数 | ELF `.data` + `.bss` | 启动已用堆 | 相对默认节省 | 每个新增任务（含栈） | 交接均值 / p99（3 次范围，`mcycle`） |
| --- | ---: | ---: | ---: | ---: | ---: |
| 99（默认） | 73,824 B | 4,232,881 B | — | 10,832 B | 6,943–7,490 / 8,985–15,161 |
| 32 | 73,824 B | 4,231,001 B | 1,880 B | 10,832 B | 6,876–7,265 / 10,026–10,970 |
| 16 | 73,824 B | 4,230,553 B | 2,328 B | 10,832 B | 6,926–8,384 / 9,811–13,705 |

启动堆取应用入口处的分配器已用字节。新增任务开销是 3 个已就绪但未运行的任务的堆增量除以 3；其中每任务 8,192 B 为栈，其余 2,640 B 含任务资源和分配器开销。节省来自启动时分配的 CPU 就绪队列，不是 ELF 静态数据或每任务对象缩小。交接数据取每次 10,000 样本的均值、p99，再报告三次运行各自的范围；这些 QEMU 数据不能证明加速，也不是实板周期。

## 单核 RV32：定时唤醒长尾探针

`wake-latency-probe` 是独立的唤醒负载，不运行默认基准的交接、队列和帧差测试。它在同一个 release 镜像中交替执行三个模式，各 256 次 FIFO 10 的 12 ms 绝对睡眠。较长的提前量避免 P4 上部分 4 ms 尝试没有进入可追踪的定时唤醒路径。采样存储在负载入口按固定容量分配，系统同时只追踪一个睡眠中的任务；全部采样结束才输出串口日志。QEMU 检查依赖项目 Rust/xtask 工具链、`qemu-system-riscv32`、Bash、`timeout`、`awk` 和 `grep`；可用 `QEMU_TIMEOUT` 覆盖默认超时（120 秒）。

```bash
bash scripts/riscv32/check-qemu-rv32-wake-latency.sh  # 只检查边界和样本数
# 专用测试板，先保存原镜像；结束后按上文恢复并复测。
P4_PROBE=rtos-perf FEATURES=wake-latency-probe scripts/p4/hello.sh flash "$port"
P4_PROBE=rtos-perf FEATURES=wake-latency-probe scripts/p4/hello.sh check "$port" >p4-wake.log
```

| 串口记录 | 序号后的字段 |
| --- | --- |
| `WAKE_CONTROL` | 关采样时的到期至返回迟到量（ns）；镜像仍含禁用的打点分支 |
| `WAKE_SAMPLE trace` | 绝对 deadline、Rust 定时器 handler 内首次单调时钟采样、匹配任务实际入队、就绪后的首次调度入口、该任务的换入尾部完成、`sleep_until` 返回后读取的时间（同一时钟，ns） |
| `WAKE_LOCK` | 同样六个时间戳，再加成功获取的 `ax-task` ticket 数、初次检查发现 owner 不匹配的次数，以及本次睡眠内的获取耗时、持有、任务上下文 IRQ-off、硬 IRQ handler 窗口的最大值（`mcycle`） |

调度入口打点位于 `schedule_current_cpu_with_entry` 建立调度帧之前，不代表所有调度入口（例如不覆盖主动 `yield`），也不限于 IRQ-return。单核 idle 唤醒可在 IRQ 返回后先按原顺序恢复周期 tick，再从抢占 guard 退出进入调度。因此“就绪 → 调度”还包含调度前的 idle 收尾，不是 IRQ 独占耗时。“调度 → 换入尾部”包含选择、换栈、切换交接和换入回调；“换入尾部 → 返回”包含余下的调度帧退出和睡眠调用收尾，不是 `sleep_until` 包装函数的独占耗时。

定时 IRQ 可能在 deadline 之前进入，服务计时器时才到期；任务入队和返回都不能早于 deadline。IRQ 打点不包含汇编入口的第一条指令。获取耗时包括无竞争的原子操作，失败的 `try_lock` 不计；持有时间可跨调度 baton，包含中断或换栈等经过时间，不等于锁内指令数。任务 IRQ-off 打点覆盖开启 IRQ 的调度 guard、任务调度帧和抢占退出至恢复 IRQ 的路径；硬 IRQ 窗口仅覆盖公共 IRQ handler 记账边界，不含整个 trap 或 IRQ-return 调度。二者都不是整机所有关中断指令的跟踪，不能和持锁最大值相加。`mcycle` 取低 32 位之差，窗口须短于一次回绕，实板可用该轮的 `PERF_CLOCK` 换算。对照三个模式的端到端迟到量可估计探针扰动，但不能把它当成精确打点成本或延迟上界。

### P4 首轮分段调查结果

本节使用加入调度入口和换入尾部打点之前的 `034943ff8`，提前量为 4 ms，不是优化前后对照。

ESP32-P4 v3.2、单核 ROM 直启、release、99 个优先级，校准约 40.002 MHz。三次复位有两组不同的样本（两次输出完全一致，仅计一次）。下表每项为两次运行各自的 P99 和最大观测值范围，不合并样本。默认整套基准（`1adf2591e`，无探针，`P4_PROBE=rtos-perf`）的到期至返回是 9.12–9.49 / 17.43–18.71 ms；它先执行 FIFO 交接且没有交替采样，不是探针模式的可比对照。

| 同镜像模式及区间 | P99（ms） | 最大观测值（ms） |
| --- | ---: | ---: |
| 关闭采样，到期 → 返回 | 4.73–5.01 | 10.22–10.87 |
| 分段采样，到期 → 返回 | 3.45–4.00 | 19.22–20.00 |
| 分段采样，到期 → IRQ | 0.039–0.052 | 5.52–6.13 |
| 分段采样，IRQ → 就绪 | 1.14–1.21 | 4.96–5.12 |
| 分段采样，就绪 → 返回 | 2.37–2.68 | 8.58–8.91 |
| 分段和周期采样，到期 → 返回 | 3.55–4.66 | 5.93–6.29 |

分段相对关采样的 P99 变化为 −1.28 / −1.01 ms，但最大观测值增加 8.35 / 9.77 ms；再启用周期采样相对仅分段的 P99 变化为 +0.10 / +0.66 ms。这些是启用打点后的实测扰动，不是可直接扣除的固定成本。两组周期采样共 16,628 次成功获取，无一次初次检查发现 owner 不匹配；样本内获取、持锁、任务 IRQ-off、硬 IRQ 窗口的最大观测值分别为 1,238、61,249、274,396、116,958 周期。P4 上最大的分段是就绪至返回，但它包含余下的 IRQ 服务、调度/切换和睡眠 API 返回等；因此追加了下文的打点。原始数据见本地 `project/evidence/perf/wake-latency/`。

### P4 就绪至返回细分（12 ms 提前量）

同一块 ESP32-P4 v3.2、单核 ROM 直启、release、默认 99 级，约 40.002 MHz。复位三次，每次每模式 256 个完整样本；第三次三种模式的原始记录与第一次完全相同，下表只计两组不同样本，列出逐组 P99 和最大观测值的范围（不合并）。

| 同镜像模式及区间 | P99（ms） | 最大观测值（ms） |
| --- | ---: | ---: |
| 关闭采样，到期 → 返回 | 6.753–6.781 | 22.877–22.930 |
| 分段采样，到期 → 返回 | 6.945–6.971 | 8.868–9.114 |
| 分段采样，到期 → IRQ | 0.037 | 1.972–2.096 |
| 分段采样，IRQ → 就绪 | 2.882–2.883 | 2.883–2.938 |
| 分段采样，就绪 → 调度入口 | 0.985–1.040 | 1.039–1.173 |
| 分段采样，调度入口 → 换入尾部 | 1.682 | 1.682–1.738 |
| 分段采样，换入尾部 → 返回 | 2.028–2.030 | 2.057–2.058 |
| 分段采样，就绪 → 返回 | 4.139–4.165 | 4.215–4.298 |
| 分段和周期采样，到期 → 返回 | 7.035–7.036 | 8.871–9.094 |

就绪后的三个区间都可见，最大的一段 P99 在换入尾部之后，而不是等待进入调度。分段、再加周期采样相对关采样的 P99 分别增加 0.165–0.218 ms、0.255–0.282 ms；关采样的最大值更高，但没有内部打点，不能归因或用作优化收益。两组周期采样共 25,222 次成功获取，未观察到一次初检 owner 不匹配。数据没有指出应缩短哪段持锁或 IRQ-off 路径；本次只改默认关闭的探针，不改调度行为或声称降低延迟。原始数据及逐样本统计见本地 `project/evidence/perf/wake-latency-tail/`。

### P4 睡眠返回优化（#41）

单核构建中，已到期的定时器不再为了清理 park ticket 进入一次 IRQ guard；`sleep_until` 收到明确的到期结果后也不再读一次时钟。尚未到期的通知仍取消定时器并重查截止时间。探针独立采样；提前通知的回归并入 RV32 调度系统测试，验证任务再次阻塞并等到原截止时间。

P4 单核约 40 MHz，12 ms 绝对睡眠；每种各 256 次，在同一 release 镜像内交错运行，采样完成后才输出串口。下表是各组独立采样所得数值的范围（不是合并后的 P99）：

| 采样 | 有效组数 | 截止至返回 P99：基线 → 优化 | 最大观测值：基线 → 优化 |
| --- | ---: | --- | --- |
| 分段，含冷启动 | 2 | 3.835–3.895 → 3.372–3.463 ms | 17.001–17.114 → 3.698–3.705 ms |
| 锁与 IRQ 窗口，预热后 | 2 | 4.022–4.074 → 3.931–3.981 ms | 4.027–4.128 → 3.997–4.036 ms |

预热后的 P99 在两组各降低约 0.09 ms（2.3%）；观测最大值分别减少约 0.03 和 0.09 ms。早期分段中基线固定先运行，最大值受首样本偏差影响，不能用来估计优化收益。预热后的四变体共 68,540 次 ticket 获取，未观察到一次初检 owner 不匹配。仅跳 guard 的任务 IRQ-off P99 在两组分别为 60,012 → 57,784、59,860 → 62,126 周期，不支持普遍缩短 IRQ-off 窗口的结论。两项合用有可重复的端到端 P99 收益；没有证明各项单独都能降低 P99，也没有建立最坏时延上界。未采纳 idle 退出读钟的候选（没有有效的同镜像分段收益证据），也未更改 IRQ 进入到就绪间的计时器语义。基线 `f1788a2ce`、实验补丁、命令和原始数据见本地 `project/evidence/perf/wake-latency-optimization/`。

## 2026-12-04 基线

[CSV](baseline.csv)中 P4 裸机和 P4 ArceOS 分开列出。P4 为 v3.2 ECO7、HP CPU0、16 MB Flash、ROM 直启；ArceOS 从 Flash XIP 运行，计时校准为 40,002,474 Hz。QEMU 为 8.2.2 TCG `virt`／`rv32`、单核、512 MiB、`-bios none`，宿主 WSL2／Intel i7-14650HX。两者用 Rust `1.102.0-nightly (8eb778d04)` release 构建，不应用同一个时钟模型。

| 观察项 | P4 实测 |
| --- | ---: |
| FIFO 任务交接，均值 / p99 | 8,586 / 28,810 周期（约 215 / 720 µs） |
| 定时到期到恢复，最小 / 均值 / p99 | 11.144 / 13.683 / 15.053 ms |
| 裸机 1 kHz tick，峰峰抖动 | 1.300 µs；1,000 个间隔中 996 个的绝对偏差 ≤250 ns |
| 裸机 alarm 到 ISR 内锁存，均值 / p99 | 1.844 / 1.875 µs |
| Queue 吞吐 / 平均延迟 | 126 msg/s / 74.528 ms |
| 160×120、5×5 块均值帧差，均值 / p99 | 165,842 / 183,072 周期（约 4.15 / 4.58 ms） |

只报告本次运行，不把结果视为实时上界、CI 阈值或 QEMU/P4 加速比。CSV 空白表示没有采集该统计量。`evidence` 列是本地 `project/evidence/perf/` 中的源日志文件名；其它环境可按上方命令从自己的 `PERF`/`P4_TICK` 输出重建表格。
