# RV32 空闲停 tick 与绝对定时唤醒

探针在单核运行，等待 FIFO 工作线程和监控线程全部退出后开始。QEMU 与 P4 均在计时窗口外先睡眠 200 ms，给上一阶段的延迟清理留出时间。每个样本验证实际进入 idle；探针本身不暂停 tick。

| 目标 | 周期 tick | 绝对截止时间偏移 | 样本数 | P99 上限 | 单样本上限 |
| --- | ---: | ---: | ---: | ---: | ---: |
| QEMU RV32 virt（CLINT） | 10 ms | 85 ms | 128 | 5 ms | 10 ms |
| ESP32-P4 v3.2（SYSTIMER） | 1 ms | 32.5 ms | 128 | 25 ms | 30 ms |

P4 从闪存执行，调度开销更高，因此两端使用不同的回归预算；这些上限不代表最坏执行时间保证。

每个样本在一个周期 tick 后阻塞。`deadline_ns` 是平台单调时钟的绝对目标时刻，`resumed_ns` 是 `sleep_until` 返回后的首次读钟。运行时在配置 clockevent 后、关闭中断执行 WFI 前采集基线，在中断处理后、恢复 tick 前结束观测。每个样本必须只完成一次 idle 等待，持续至少四个 tick 周期；已配置截止时间与目标相同、周期 tick 为零、且恰好交付一次 clockevent。这里观测的是运行时已提交给物理计时器的截止时间，不是寄存器回读；计数不含被 clockevent 层拒绝的过早硬件中断。

任务不得提前恢复。迟到量为 `resumed_ns - deadline_ns`，报告最近秩 P50/P99、最大值和超过单样本上限的数量。串口输出不计入观测窗口。最后两个同优先级 CPU 密集型 RR 线程各须得到多段时间片，并观测到周期 tick。`RV32_NOHZ_OK` 表示行为检查通过，`RV32_NOHZ_LATENCY_OK` 表示延迟达标。即使延迟超限，也继续验证 RR 恢复；只有显式选择探针的命令才要求两个标记。

在仓库根目录执行：

```sh
set -o pipefail
RV32_NOHZ_PROBE=1 ./scripts/riscv32/check-qemu-rv32-sched-app.sh 2>&1 | tee qemu-nohz.log
RV32_NOHZ_PROBE=1 P4_PROBE=sched ./scripts/p4/hello.sh flash PORT
RV32_NOHZ_PROBE=1 P4_PROBE=sched ./scripts/p4/hello.sh check PORT 2>&1 | tee p4-nohz.log
```

P4 烧录会替换已安装镜像，必要时先备份。WSL 使用 Windows 版工具时设置 `ESPFLASH=espflash.exe`，端口填 Windows COM 名称。分别保存两端原始日志，不合并样本或阈值。

QEMU 负对照：临时仅移除运行时 idle 路径中 `stop_current_scheduler_tick_for_idle()` 的调用，再运行上述 QEMU 命令。等待次数或周期 tick 断言必须失败；完成后恢复该调用。
