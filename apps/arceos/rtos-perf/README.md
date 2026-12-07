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
