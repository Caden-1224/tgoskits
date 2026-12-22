# ESP32-P4 裸机探针

`p4-hello` 在 HP CPU0 上验证片内 L2MEM 装载、`.bss` 清零和轮询 UART0，通过后输出 `P4_HELLO_OK`。`p4-clic` 验证单个 SYSTIMER 中断，`p4-tick` 验证 1 kHz 周期中断和到达间隔。三者均不链接 ArceOS，不启用 CPU1、PSRAM，也不使用堆。板上的 UART0 波特率沿用 ROM／二级 bootloader 的 115200 8N1。

## P4 累计验收镜像

P4 交付镜像必须累计：每张新增 P4 功能的票都从上一版已验收镜像的配置出发，保留同目标下已验收、可共存的功能和回归入口，加入新功能。实板验收用**同一次构建、同一个镜像 SHA-256**验证新项和保留下来的回归项；可以在同一镜像中分阶段运行，不要求同时打开所有功能，也不要求在主演示里逐项展示。归档提交、构建配置、镜像哈希、验证覆盖和原始日志；只通过新功能的独立探针不算通过累计验收。

裸机 bring-up、隔离 A/B 和故障定位仍可以构建独立探针。不同构建配置（如软硬浮点、裸机/ArceOS）分开验收时，记录具体冲突、覆盖范围和实板记录。P4 ArceOS 累计镜像默认双核；单核保留显式回归入口。裸机探针和 QEMU RV32 的默认配置不变。

P4 不再区分快速/非快速镜像：交付只保留默认双核累计镜像（无参数 `scripts/p4/build-cumulative.sh`），唯一归档路径为 `project/evidence/p4-bsp/p4-cumulative-smp.bin`；规则见 `project/agents/working-rules.md` §5。构建与串口检查见[累计镜像使用说明](../../apps/arceos/p4-io-demo/README.md#p4-累计验收镜像)。

## 构建、烧录、监控

在仓库根目录运行。需要仓库固定的 Rust nightly、`rust-src`、GNU RISC-V 工具（Ubuntu：`binutils-riscv64-linux-gnu`）及 `espflash` 4.7。WSL 如不能访问板载 CH343，可以使用 Windows 版 `espflash.exe` 和实际的 `COM` 端口：

```bash
export ESPFLASH='/mnt/c/Users/<Windows用户名>/.local/bin/espflash.exe' # 替换路径；原生 Linux 不需设置
scripts/p4/hello.sh build
scripts/p4/hello.sh flash COM5
scripts/p4/hello.sh monitor COM5
```

`build` 不访问板卡，会打印镜像大小和链接 map。`flash` 会探测 revision，然后写入 Flash `0x0`，**覆盖现有启动镜像**。仅支持 Secure Boot 和 Flash Encryption 均关闭的开发板。Linux 使用实际设备名（如 `/dev/ttyUSB0`）。

- v3.x 默认 ROM 直启；若直启不可用，运行 `scripts/p4/hello.sh flash COM5 --idf` 使用 ESP-IDF 二级 bootloader。两条路径均在 Waveshare ESP32-P4-WIFI6-DEV-KIT v3.2（16 MB Flash）验证。
- v3.0 之前自动选择旧版 ESP-IDF bootloader 和旧版 L2MEM 布局；镜像可离线构建，未验证旧版实板。其他 major revision 拒绝烧录。
- `scripts/p4/hello.sh build idf-v3` 和 `scripts/p4/hello.sh build idf-legacy` 可分别生成两种 16 MB 回退镜像。产物在 `target/p4/v3/` 和 `target/p4/legacy/`。

复测时重新运行 `monitor` 触发复位，确认单次 `P4_HELLO_OK`、无看门狗重启。检查直启路径时，还应确认串口无 ESP-IDF 二级 bootloader 日志。ROM 优先尝试 Flash `0x2000` 的普通启动头，因此直启镜像覆盖该头所在扇区；否则从 ESP-IDF 切回来仍可能启动旧镜像。

## 启动分段、UART0 与运行期控制台（#49–#50）

ArceOS 直启时，ROM/二级 bootloader 已完成 UART0 的引脚、时钟和 115200 8N1 配置；平台层不重新配置这些参数，保留轮询 TX 写入。`_start` 先保持中断关闭、设置启动栈并清 `.bss`，不会在 SYSTIMER 启动前假装有板端时间戳。

`setup_timer_route` 启动 SYSTIMER UNIT0（40 MHz XTAL ÷ 2.5 = 16 MHz）后才建立板端时基。平台在三个位置记录该时基：UNIT0 启动、`init_early` 完成（含 `init_scheduler_clock`）、`init_later` 完成。应用据此输出 `P4_BOOT_PHASE phase=app_main|console_ready|first_help|self_check`；`wait_ns` 包含用户/终端发送延迟，主机端到端时间必须另测。ROM、加载器和 UNIT0 启动前的耗时不在该时基内，也不能用 `P4_PROBE=tick` 的 mcycle 校准替代。

#50 将运行期 RX 接到中断：UART0 外设源 31 经 Interrupt Matrix `0x500d_607c` 路由到 CPU0 CLIC 线 17，平台 `ConsoleIf` 提供该 IRQ 并在 `handle_irq` 中对观察到的挂起位 W1C、处理 `RXFIFO_OVF` 的 FIFO 复位；SYSTIMER 线 16 和 MSIP 线 3 不变。`ax_runtime` 的 raw console 在关闭 RX IRQ 后排空启动残留，再由唯一 ISR 把字节搬进 512 项有界 SPSC 并唤醒任务；余量低于 160 项时节流保留设备 FIFO 字节，溢出以 `RxItem::Overrun` 交给应用丢弃残行。`take_input()` 失败时打印 `P4_UART_FALLBACK mode=polling` 并退回单读者轮询。`#49` 的早期 TX 与启动分段保留；#51 bench 模式跳过累计自检与独立 ticker；默认累计镜像内置交互命令 `help`、`echo`、`status`、`freertos`、`watch`、`timer`、`stop`、`timing`、`wake`，由应用任务层处理。完整自检期间输出 `P4_BOOT_PROGRESS step=1/7..6/7`，并在约 90–96 秒后进入控制台；溢出时仅输出一行 `P4_UART_RX_OVERFLOW discarded_partial_line` 并丢弃残行直到下一个 LF。启动对照见 [#49 记录](../../project/evidence/p4-bsp/49/functional.md)，中断接管、宿主测试、实板日志与边界见 [#50 记录](../../project/evidence/p4-bsp/50/concurrency.md)。 #51 另加单板实时性对照：轮询 bench 路径通过平台 `poll_rx_overflow()` 读取 `INT_RAW` 的 `RXFIFO_OVF` 并复用同一 `CONF0.RX_RST` 复位恢复，输出 `P4_BENCH_REPORT`/`P4_BENCH_RX`；中断与轮询同为 CPU0、优先级 1、另一核空闲，结果和限制见 [#51 记录](../../project/evidence/p4-bsp/51/performance.md)。

2026-12-14 历史实板结果（快速模式已按单镜像规则移除，仅保留日志/哈希）：原快速镜像在 COM5 冷启动 5/5 成功，首次有效 `help` 回复中位数 5327.2 ms（#47 基线 93532.0 ms）；默认双核完整自检、单核完整自检和硬浮点 CGU=1 启动分别通过。注意存在一个布局敏感启动问题：多一个格式化参数构建出的 `54d1b31f...` 镜像会卡在启动阶段，已回退并保留[拒绝记录](../../project/evidence/p4-bsp/49/reproduction/rejected-54d1.md)，根因仍 open。

### #54 启动期外设中断路由

双核累计镜像默认仍走 CPU0。`set_peripheral_irq_target(source, cpu)` 只接受已登记的源（当前 UART0，31）和在线核；`set_uart_irq_target` 是其快捷入口。驱动屏蔽设备源后由 `claim_uart_irq` 一次性断开另一核、写入目标核矩阵（CPU0 `0x500d_607c`，CPU1 `0x500d_687c`），注册单核 `PerCpu` action 并在该核开启 CLIC 17，RX worker 创建后才开设备源。再次认领或认领后换核返回 `Busy`。`rearm` 只开源，不改矩阵。RX FIFO 满阈值为 32，短命令靠空闲超时送达。双核累计控制台另有 `devices`、`tasks` 和 `exp`；显式指定组别时 IRQ 初始化失败不会回退轮询。参见[实板对照](../../apps/arceos/p4-io-demo/README.md#双核-uart-中断路由与唤醒)。

## CLIC 单源中断探针（仅 v3.x）

复用相同的镜像和启动流程，设置 `P4_PROBE=clic` 选择 `p4-clic`。默认仍然构建 `p4-hello`。

```bash
export P4_PROBE=clic
scripts/p4/hello.sh build
scripts/p4/hello.sh flash COM5
scripts/p4/hello.sh check COM5
```

也支持 `flash COM5 --idf`；v3.0 以前的 CLIC 配置布局和阈值接口不同，因此脚本拒绝旧 revision，探针在访问 CLIC 前也通过只读 silicon revision 寄存器验证实际芯片。`check` 复位并监控 15 秒，要求串口中恰好一次 `P4_CLIC_START`，随后恰好一次 `P4_CLIC_OK masked=1 returned=2 repeats=0`，没有 `P4_CLIC_FAILED` 或重启；否则退出非零。`monitor` 若需交互观察仍可单独运行。

- **CLIC 与 PLIC 不同**：P4 的 `mtvec.MODE` 固定为 3；`SHV=0` 让所有非向量中断和异常进入 64 字节对齐的 `mtvec.BASE`。`mie/mip` 不用于 CLIC。`mcause` 的 `CODE[5:0]` 为中断 ID，之前的特权级/中断等级信息由 CLIC 保存并经 `mret` 恢复。CLIC 无 PLIC claim/complete 事务。
- **单源**：启动时关闭 CPU0 全局中断以及 CLIC 的 CLINT 本地线（3、7）和外部线（16–47），复位 Interrupt Matrix 和 SYSTIMER，仅将 CPU0 `SYSTIMER_TARGET0`（`0x500d60d4`）映射到 CLIC ID 16，配置高电平、M-mode、非向量。v3.x 的 `mcliccfg.MNLBITS=3`，等级为 `0x3f`（Level 1）；`mintthresh=0x3f` 时屏蔽该等级，降为 `0x1f` 时放行。
- **进入/返回/清除**：UNIT0 使用 40 MHz XTAL ÷ 2.5（16 MHz）；两次分别设置 2 ms 后的 one-shot alarm。第一次先以同等级阈值观察 10 ms，确认 SYSTIMER 和 CLIC 已挂起而 ISR 次数仍为零；降阈值后再观察 10 ms，确认返回到主程序、次数恰为 1、两处 pending 均清零。第二次重新布防、观察并确认次数恰为 2。观察期间 MIE 和 CLIC line 保持使能，不通过屏蔽掩盖重复进入。ISR 只保存它使用的临时寄存器、读取 `mcycle`、写 SYSTIMER W1C 清除设备电平、记录采样和递增计数并 `mret`；串口输出在主程序执行。最后关闭中断和映射。其他 trap 不返回。此入口只用于裸机探针，不作为 ArceOS 通用 trap frame；单次中断不证明 1 kHz tick 或调度。

寄存器与修订差异依据：[ESP32-P4 TRM](https://www.espressif.com/sites/default/files/documentation/esp32-p4_technical_reference_manual_en.pdf) §2.9.2（pp. 132–137，CLIC）、§14.4.2（p. 1227，Matrix 映射）、§17（SYSTIMER）；ESP-IDF [`clic_reg.h`](https://github.com/espressif/esp-idf/blob/c5e7775/components/soc/esp32p4/include/soc/clic_reg.h)、[`interrupt_reg.h`](https://github.com/espressif/esp-idf/blob/c5e7775/components/soc/esp32p4/include/soc/interrupt_reg.h)、[`efuse_ll.h`](https://github.com/espressif/esp-idf/blob/c5e7775/components/hal/esp32p4/include/hal/efuse_ll.h)（只读芯片版本）、[`vectors_clic.S`](https://github.com/espressif/esp-idf/blob/c5e7775/components/riscv/vectors_clic.S)、[`systimer_ll.h`](https://github.com/espressif/esp-idf/blob/c5e7775/components/esp_hal_systimer/esp32p4/include/hal/systimer_ll.h)、[`systimer.c`](https://github.com/espressif/esp-idf/blob/c5e7775/components/esp_hw_support/port/esp32p4/systimer.c) 和 hw_ver3 的 [`hp_sys_clkrst_reg.h`](https://github.com/espressif/esp-idf/blob/c5e7775/components/soc/esp32p4/register/hw_ver3/soc/hp_sys_clkrst_reg.h)（时钟与复位）、[`interrupt_core0_reg.h`](https://github.com/espressif/esp-idf/blob/c5e7775/components/soc/esp32p4/register/hw_ver3/soc/interrupt_core0_reg.h)。

## SYSTIMER 1 kHz tick 探针（仅 v3.x）

```bash
export P4_PROBE=tick
scripts/p4/hello.sh build
scripts/p4/hello.sh flash COM5
scripts/p4/hello.sh check COM5
```

沿用单源 CLIC 初始化和退出路径。选择 **SYSTIMER UNIT0 / TARGET0**，40 MHz XTAL 经固定 2.5 分频为 16 MHz。按 TRM §17.7.3，先写入 `TARGET0_PERIOD=16000`（`PERIOD_MODE` 保持为 0）并用 `COMP0_LOAD` 装载，再置 `PERIOD_MODE`、启动比较器、打开设备中断。由硬件自动产生周期中断，不使用 CLINT，也不在 ISR 中重设 deadline。寄存器定义见 TRM §17 与上面的 ESP-IDF `systimer_ll.h`、`systimer.c`。

测量流程与判据：

- 不假定 CPU 主频。开始前用 SYSTIMER UNIT0 的 100 ms 窗口校准 `mcycle`（TRM §2.5，寄存器 2.37/2.42），假定本次短测量期间 CPU 与 XTAL 频率保持稳定。ISR 保存 `t0..t3`，早期读取低 32 位 `mcycle`，清外设 pending，将时间戳写入预分配的 1001 个 `u32` 槽位并计数；无轮询、调度、动态分配或串口操作。汇编有数组边界检查，超过容量只继续计数。
- 主程序观察 SYSTIMER 和计数，2 s 内必须收集恰好 1001 个时间戳，关闭中断后以相邻时间戳的模 2³² 差值计算 1000 个间隔；输出校准主频、SYSTIMER 观测窗口、最小/平均/最大周期及峰峰抖动（max−min，单位 ns）。
- `P4_TICK_OK` 仅在所有 1000 个间隔均落在 950–1050 µs、平均值落在 990–1010 µs、SYSTIMER 观测窗口落在 999–1003 ms 时输出（起始 comparator 相位及主程序观测允许少量误差）。故漏掉一个 tick、重复中断、2 kHz 或明显异常抖动均不能通过。`check` 要求启动及成功标记各一次且无失败或重启；超时退出非零。
- 此处测量的是**空载裸机 ISR 到达间隔**，CPU 周期相对板上同一 XTAL 基准，不是外部示波器绝对频率、ISR 执行耗时、负载下抖动或 ArceOS 抢占延迟。探针运行结束即关闭周期中断，不证明长期稳定性或任务调度。

## ArceOS FIFO 调度（仅 v3.x ROM 直启）

```bash
export P4_PROBE=sched
scripts/p4/hello.sh build
scripts/p4/hello.sh flash COM5
scripts/p4/hello.sh check COM5
```

在仓库根目录执行。`check` 要求 ArceOS 报告 `platform = esp32p4`、三个 FIFO 工作者按 `high,mid,low` 运行、高/中优先级和监控线程抢占忙等中的低优先级线程、输出每任务和全局调度数据，最后恰好一次 `P4_SCHED_OK`。镜像、ELF 和链接 map 保存在 `target/p4/arceos/`。这条路径不支持 `--idf` 或旧 revision；旧探针的 IDF 回退不变。

- **启动与内存**：`os/arceos/configs/esp32p4.toml` 复用 axbuild 的裸机 RV32 构建入口。ROM 直接从 `0x40000000` 映射 flash；magic 后在 `+8` 进入 `_head`。代码和只读数据在 flash 执行或读取（XIP）；保留 `0x2000` 处的失效启动头，避免 ROM 误选旧 IDF。启动代码通过非缓存别名复制 `.data` 到 L2MEM、清 `.bss` 并安装单核 CPU-local 区。启动栈 32 KiB；其余栈和堆也只使用 `0x4ff80000..0x4ffa96b0`，不需要 PSRAM。目标默认用 RV32IMAC/ILP32；另有显式 RV32IMAFC/ILP32F 双核验收配置，不替换默认镜像。参见[应用构建和验收](../../apps/arceos/p4-io-demo/README.md#可选双核-rv32f-硬浮点)。
- **中断**：运行时复用 SYSTIMER/CLIC 单源路由，按 ArceOS clockevent 的绝对 deadline 设置单次比较器（调度 tick 配置 1 ms）；已过期 deadline 至少延后一个 SYSTIMER tick。不使用测量探针的固定周期 ISR。RV32 trap 入口在任务栈保存整数寄存器和机器 CSR；先以 MIE 关闭的 `mret` 退出 CLIC 的活动等级，再进入公共 IRQ dispatch，避免切去另一任务后旧 CLIC 等级屏蔽同源中断。最终返回恢复原 `mcause`、`mstatus`、`mepc`。不支持 CPU1、嵌套中断或用户态。
- **调度**：复用 `qemu-rv32-sched` 的 FIFO 场景，不在 P4 上运行 QEMU 的 RR 阶段。单独验证等待队列选择（`WAKE_ORDER=high,mid,low`），再让三个任务按 `READY_ORDER=low,mid,high` 全部就绪，最后验证 run queue 按优先级分派。调度表容量 32，服务线程与 demo 线程使用 8 KiB 栈。`runs` 是任务体入口次数（监控为采样轮数）；`run_wall_ns` 是墙钟时间（忙等任务包含被抢占的时间），不是 CPU 执行时间。`wake_latency_ns` 是软件睡眠到期至恢复的延迟，不是硬件 IRQ 响应时间；未做定时睡眠的任务显示 `N/A`。`SCHED_SWITCHES` 是全局切换快照。不同平台的主频、时钟与串口开销不同，不能用绝对值横比性能。

### HP 双核

`ax-hal` 要求双核累计镜像同时启用 P4 `smp` 和 `--smp 2`。以下与前节的独立单核 FIFO 探针配置不同。

- **CPU1 入口**：[ESP-IDF `start_other_core()`](https://github.com/espressif/esp-idf/blob/c5e7775/components/esp_system/port/cpu_start.c) 先解除 CPU1 stall，再打开时钟、解除复位，最后以 [`ets_set_appcpu_boot_addr`](https://github.com/espressif/esp-idf/blob/c5e7775/components/esp_rom/esp32p4/ld/esp32p4.rom.ld)（`0x4fc000a8`）设置入口。[P4 `cpu_utility_ll.h`](https://github.com/espressif/esp-idf/blob/c5e7775/components/hal/esp32p4/include/hal/cpu_utility_ll.h) 用 PMU 的 `hpcore1_stall_code = 0xff` 解除 stall，并等待 `CORE1_CORESTALLED_ST` 清零。CPU0 为固定双核拓扑在 L2MEM 预留两份按模板对齐的 CPU-local 存储；候选启动栈分别为 16 KiB、8 KiB。CPU1 从内部 RAM 入口校验 `mhartid`，再进入 flash XIP 安装自己的 CLIC 向量、绑定已初始化的 CPU-local 区并交给 `rust_main_secondary()`。
- **MSIP**：[ESP32-P4 TRM](https://www.espressif.com/sites/default/files/documentation/esp32-p4_technical_reference_manual_en.pdf) §2.8、§2.9.3：从发送核看，本核 CLINT MSIP 为 `0x2000_0000`，对端为 `0x2001_0000`，不是按绝对 hart ID 索引。写 bit 0 置位，接收核通过自己的 `clicintie[3]` 启用 CLIC 3；在公共 IRQ 分派前通过本核 MSIP 写零清源，并按设备与共享内存语义排序。不经外设中断矩阵；ESP-IDF `crosscore_int.c` 的 `FROM_CPU_INTRn` 是另一条路径。
- **共享设备与原子操作**：候选对 [`rv32-m-atomic.rs`](../rv32-m-atomic.rs) 的 64 位操作同时关闭本核 MIE 和获取共享的 32 位原子锁。两核分别使用 SYSTIMER TARGET0、TARGET1；共享配置和 UNIT0 快照在同一 IRQ-save 锁下操作。UART 轮询 TX 写入与 RX 中断搬运/读取分别串行化（#50）。

ESP32-P4 v3.2 实板上，同一双核镜像通过 CLIC 对照、双向各 32 次 MSIP、跨 32 位进位的 20,000 次原子累加及屏蔽目标核定时器 IRQ 后的双向 FIFO 抢占，也通过既有 FIFO、NOHZ、性能、唤醒分析和当时的串口调度门禁。CPU0 的应用入口在启动初始化函数返回后才运行，以免保留启动帧挤占同一栈上的 M-mode IRQ 空间。单独的 `P4_SMP_OK` 不代替累计验收。

## 性能基准（独立镜像）

`P4_PROBE=rtos-perf` 测量等优先级 FIFO 主动让出后的任务交接、定时到期到任务恢复和 Queue。`P4_PROBE=irq-latency` 是独立裸机镜像：在 HP CPU0 只启用 SYSTIMER TARGET0，读取比较器 deadline 到 ISR 入口内 UNIT0 latch 的差值。另用 `P4_PROBE=tick` 测周期到达间隔；三者的测量边界不能互换。复现命令与判读见 [`rtos-perf`](../../apps/arceos/rtos-perf/README.md)。

## 地址和启动契约

- 旧 hello 及 CLIC/tick 探针的 v3.x RAM 窗口为 `0x4ff80000..0x4ffa96b0`，避开 L2 cache 的最大分区和 ROM 保留缓冲区；旧版使用 `0x4ff00000..0x4ff296b0`。`.text`、`.rodata`、`.data`、`.bss`、16 KiB `.stack` 和剩余的 `.heap` 见 `p4-hello.map`。
- TCM `0x30100000..0x30102000`、HP MMIO `0x50000000..0x50100000`、LP MMIO `0x50110000..0x50130000` 不放置可加载段。UART0、TIMG0 和 LP_WDT 的寄存器只在平台层访问。
- 直启加载器通过片内 RAM 的非缓存别名复制 `.text/.rodata/.data`，同步后跳到 `_start`。ESP-IDF 从 `.flash.appdesc` 和 `.flash.entry` 建立两个 Flash 映射，并用 `_idf_start` 跳到同一个 RAM 入口。`_start` 保持中断关闭，设置启动栈，清 `.bss`；`p4-hello` 检查数据段及看门狗状态后才输出标记。`p4-clic` 和 `p4-tick` 检查看门狗和中断语义，不单独检查 `.data`。`.rodata` 末尾按 4 字节对齐，即使 `.data` 为空也满足直启加载器整字复制的约束。

依据：[ESP32-P4 TRM](https://www.espressif.com/sites/default/files/documentation/esp32-p4_technical_reference_manual_en.pdf) §9.3.1（L2MEM 别名）、§13.2（启动格式）、§19.2.2.4（Flash 启动保护）和 UART 寄存器章节；[ESP-IDF 的 SRAM/TCM 布局](https://github.com/espressif/esp-idf/blob/master/components/esp_system/ld/esp32p4/memory.ld.in)及[二级 bootloader 链接布局](https://github.com/espressif/esp-idf/blob/master/components/bootloader/subproject/main/ld/esp32p4/bootloader.memory.ld.in)。
