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
