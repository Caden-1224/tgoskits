# RV32 空闲停 tick 与绝对定时唤醒

探针在单核运行，等待 FIFO 工作线程和监控线程全部退出后开始。QEMU 与 P4 均在计时窗口外先睡眠 200 ms，给上一阶段的延迟清理留出时间。每个样本验证实际进入 idle；探针本身不暂停 tick。

| 目标 | 周期 tick | 绝对截止时间偏移 | 样本数 | P99 上限 | 单样本上限 |
| --- | ---: | ---: | ---: | ---: | ---: |
| QEMU RV32 virt（CLINT） | 10 ms | 85 ms | 128 | 5 ms | 10 ms |
| ESP32-P4 v3.2（SYSTIMER） | 1 ms | 32.5 ms | 128 | 25 ms | 30 ms |

P4 从闪存执行，调度开销更高，因此两端使用不同的回归预算；这些上限不代表最坏执行时间保证。

每个样本在一个周期 tick 后阻塞。`deadline_ns` 是平台单调时钟的绝对目标时刻，`resumed_ns` 是 `sleep_until` 返回后的首次读钟。运行时在配置 clockevent 后、关闭中断执行 WFI 前采集基线，在中断处理后、恢复 tick 前结束观测。每个样本必须只完成一次 idle 等待，持续至少四个 tick 周期；已配置截止时间与目标相同、周期 tick 为零、且恰好交付一次 clockevent。这里观测的是运行时已提交给物理计时器的截止时间，不是寄存器回读；计数不含被 clockevent 层拒绝的过早硬件中断。

任务不得提前恢复。迟到量为 `resumed_ns - deadline_ns`，报告最近秩 P50/P99、最大值和超过单样本上限的数量。串口输出不计入观测窗口。最后两个同优先级 CPU 密集型 RR 线程各须得到多段时间片，并观测到周期 tick。`RV32_NOHZ_OK` 表示行为检查通过，`RV32_NOHZ_LATENCY_OK` 表示延迟达标。即使延迟超限，也继续验证 RR 恢复；只有显式选择探针的命令才要求两个标记。

## 1. 原始检查

在仓库根目录用 Bash 执行，分别记录 QEMU 和板端结果。

```sh
set -o pipefail
RV32_NOHZ_PROBE=1 ./scripts/riscv32/check-qemu-rv32-sched-app.sh 2>&1 | tee qemu-nohz.log
RV32_NOHZ_PROBE=1 P4_PROBE=sched ./scripts/p4/hello.sh flash PORT
RV32_NOHZ_PROBE=1 P4_PROBE=sched ./scripts/p4/hello.sh check PORT 2>&1 | tee p4-nohz.log
```

P4 烧录会替换已安装镜像，必要时先备份。WSL 使用 Windows 版工具时设置 `ESPFLASH=espflash.exe`，端口填 Windows COM 名称。分别保存两端原始日志，不合并样本或阈值。

QEMU 负对照：临时仅移除运行时 idle 路径中 `stop_current_scheduler_tick_for_idle()` 的调用，再运行上述 QEMU 命令。等待次数或周期 tick 断言必须失败；完成后恢复该调用。

## 2. WSL2 宿主对照

QEMU 在客机执行 WFI 后可能等到宿主 `ppoll` 超时才交付定时器中断。宿主从空闲恢复的开销也计入 `resumed_ns - deadline_ns`。以下两组都在 Linux 逻辑 CPU 2 上运行同一个检查器，保留原始时钟、样本、断言和退出码。先确认该 CPU 可用，使用已完成构建的独立工作目录，避免把冷构建超时计作唤醒失败。

### 2.1 仅绑核

用此命令观察宿主允许空闲时的表现。每次运行独立保存日志和退出码，失败也保留。

```bash
out=$(mktemp -d) || exit 1
echo "NOHZ A $out"
status=0
taskset -c 2 env RV32_NOHZ_PROBE=1 ./scripts/riscv32/check-qemu-rv32-sched-app.sh >"$out/run.log" 2>&1 || status=$?
echo "$status" >"$out/run.exit"
(exit "$status")
```

### 2.2 显式保持宿主 CPU 可运行

**仅在允许占用一个逻辑 CPU 时单独执行此段。** `SCHED_IDLE` 忙循环会用满该 CPU 的空闲时间并增加功耗。它只在本批运行，原始检查不会启动它。需要 Linux 的 `taskset`、`chrt` 和 `setpriv`。客机仍须进入 idle，禁止扣除宿主耗时。按 A1、B1、B2、A2、A3、B3 顺序分别记录三对结果，每批单独判定。

```bash
bash <<'NOHZ'
set -eu
out=$(mktemp -d)
echo "NOHZ B $out — SCHED_IDLE busy loop on host CPU 2" >&2
taskset -c 2 chrt --idle 0 setpriv --pdeathsig KILL bash -c 'while :; do :; done' &
holder=$!
trap 'kill "$holder" 2>/dev/null || :; wait "$holder" || :' EXIT
status=0
taskset -c 2 env RV32_NOHZ_PROBE=1 ./scripts/riscv32/check-qemu-rv32-sched-app.sh >"$out/run.log" 2>&1 || status=$?
echo "$status" >"$out/run.exit"
kill -0 "$holder" || exit 1
exit "$status"
NOHZ
```

用 `RV32_NOHZ_WAKE` 的 `irq_entry_ns - deadline_ns` 和 `resumed_ns - irq_entry_ns` 区分中断处理入口前后的迟到。`irq_entry_ns` 取自运行时定时器处理函数首次读钟。B 组通过只说明该宿主条件下达到预算，不能覆盖 A 组或原始命令的失败。
