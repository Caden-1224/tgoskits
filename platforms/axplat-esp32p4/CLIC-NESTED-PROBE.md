# ESP32-P4 v3.x CLIC 嵌套中断探针

## 1. 中断实验

`p4-clic-nested` 通过 `probe_clic_nested()` 在裸机 HP CPU0 上独占 CLIC 和 SYSTIMER；CPU1 保持停驻。探针使用独立的 `p4_clic_nested_entry`，不改变 ArceOS 的中断处理策略。

[P4 累计镜像](../../apps/arceos/p4-model-demo/README.md#p4-累计验收镜像)在 ArceOS 初始化前运行同一实验；成功后恢复运行时向量、阈值和 `mcountinhibit`，运行时再重新初始化定时器和矩阵。累计串口验收必须在同一轮启动中同时看到两个对照结果和后续的调度、性能、模型与 UART 结果。裸机复现只用于隔离问题。

### 1.1 中断源和等级

`init_timer_irq()` 配置 CPU0 Interrupt Matrix、CLIC 非向量入口和 `MNLBITS = 3`，然后 `probe_clic_nested()` 增加第二路。两路都是 SYSTIMER UNIT0 的 one-shot 电平源，使用同一个 16 MHz 时间基准，但各自拥有比较器和挂起位。

| SYSTIMER 源 | CPU0 Matrix 映射寄存器 | CLIC ID | `clicintctl` / 有效等级 |
| --- | --- | --- | --- |
| `TARGET0`（低） | `0x500d60d4` | 16 | `0x3f`（等级字段 1） |
| `TARGET1`（高） | `0x500d60d8` | 17 | `0x7f`（等级字段 3） |

来源、路由和等级定义见 [ESP32-P4 TRM](https://documentation.espressif.com/esp32-p4_technical_reference_manual_en.pdf) §2.9.2、§14.4.2 和 §17.7.2，以及 ESP-IDF [v3 Matrix 寄存器](https://github.com/espressif/esp-idf/blob/c5e7775/components/soc/esp32p4/register/hw_ver3/soc/interrupt_core0_reg.h) 和 [v3 SYSTIMER 寄存器](https://github.com/espressif/esp-idf/blob/c5e7775/components/soc/esp32p4/register/hw_ver3/soc/systimer_reg.h)。阈值读写采用 ESP-IDF [标准 CLIC CSR 分支](https://github.com/espressif/esp-idf/blob/c5e7775/components/riscv/include/riscv/csr_clic.h) 的 `0x347` 低字节编码，不照搬 TRM 中的高字节位图。

### 1.2 抢占与对照

`low_handler()` 清除低优源，然后将高优源设在 UNIT0 当前观测值之后 1,600 tick（100 µs），确认布防时截止点尚未到达，之后开启 MIE 并执行固定指令循环。两种模式运行同一段控制流和负载，只切换阈值；`trial()` 必须验证以下两类结果。

| 模式 | 低优 ISR 中的阈值 | 通过条件 |
| --- | --- | --- |
| `nested` | `0x1f` | `1234`：低优进入、高优进入、高优返回、低优返回。高优入口的 `mcause.MPIL` 是 `0x3f`，低优恢复后 `mintstatus.MIL` 回到 `0x3f`。 |
| `masked` | `0x7f` | `14`：低优返回时高优源仍在 SYSTIMER 和 CLIC 两处挂起。前台降阈值至 `0x1f` 后才交付高优中断，完整轨迹为 `1423`；高优入口的 `MPIL` 是 `0`。 |

两种模式都验证外层返回后的 `MIL = 0`、MIE 恢复、两路挂起均清除，并保持 MIE 开启一段观察窗口，拒绝重复进入。汇编入口在每一层分别保存 `mepc` 和 `mcause`，避免内层覆盖外层 `mret` 所需的返回地址、MPIL、MPIE 和 MPP。`P4_CLIC_NESTED_TRACE` 输出的 CSR 数组顺序为 `[mcause, mintstatus, mintthresh, mstatus]`；`csr_foreground` 在对照模式降阈值之前采样。

## 2. 复现与读数

只用 ESP32-P4 v3.x 的 ROM direct 镜像。仓库根目录的复现命令如下；`PORT` 设为测试板端口，串口日志保留用于复核。

```bash
P4_PROBE=clic-nested scripts/p4/hello.sh build direct
P4_PROBE=clic-nested scripts/p4/hello.sh flash "$PORT"
set -o pipefail
P4_PROBE=clic-nested scripts/p4/hello.sh check "$PORT" | tee p4-clic-nested.log
P4_PROBE=clic-nested scripts/p4/hello.sh check-log p4-clic-nested.log
```

`measure()` 每种模式采集 32 次；`P4_CLIC_NESTED_TIMING` 输出最小值、最大值和直方图（`bins_le_ticks` 为每桶的包含式上界，最后一个 `counts` 元素是溢出桶）。每 tick 为 62.5 ns。观测边界是 TARGET1 比较器编程的到期 tick 到 `high_handler()` 中锁存 UNIT0 的 tick；包含硬件交付、软件入口和锁存开销，不是示波器测量或纯硬件入口延迟。`P4_CLIC_NESTED_OK` 只在两种模式的全部试验通过后打印。
