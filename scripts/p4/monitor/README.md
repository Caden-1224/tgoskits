# P4 USB 串口实验面板

在桌面 Chrome 或 Edge 中直接打开 [index.html](index.html)。页面在本机运行，无需安装依赖、启动服务器或联网。串口只在点选端口后打开。默认进入「控制台」，连接与切换到「监控」均不会发送命令；按需点击命令按钮或在控制台输入受支持的命令。监控页被动展示板端状态、趋势和轮次详情。回放和导出不需要 Web Serial。

## 1. 离线复现

点击「选择日志」，选择 UTF-8 原始日志或面板保存的 JSON。回放不发送任何命令。先试以下仓库根目录下的记录。

| 输入 | 可核对的输出 |
| --- | --- |
| `project/evidence/p4-bsp/50/reproduction/final-default-uart-live-check.log` | NOHZ 启动探针的 128 个唤醒点，睡眠 32.5 ms，板端 p99 为 8085.312 µs |
| `project/evidence/p4-bsp/51/reproduction/final-irq-run.log` | #51 的 idle、steady、burst 三轮汇总，突发溢出 11 次，恢复 20/20。该格式没有逐点样本 |
| `project/evidence/p4-bsp/51/reproduction/final-poll-run.log` | 历史启动超时，零轮结果 |
| `scripts/p4/experiment.ps1` 保存的 UTF-8 日志 | v1 逐轮曲线、实际核号、工作批数、编号收包和丢失。保留 `P4_HOST_WRITE` 以核对实际发送量 |
| `scripts/p4/io-check.ps1` 保存的 UTF-8 日志 | #57 空载、CPU 复制、GDMA 复制的校验吞吐与周期迟到，首个校验成功事务的核号与时间线，以及停止和超时结果 |

在仓库根目录用 Node.js 22 或更新版运行测试和命令行回放。测试使用本地 `project/` 下的原始证据，普通源码检出可能不含这些日志。

```bash
node --test scripts/p4/monitor/test.js
log=project/evidence/p4-bsp/51/reproduction/final-irq-run.log
node scripts/p4/monitor/monitor.js "$log" csv
node scripts/p4/monitor/monitor.js "$log" json > session.json
node scripts/p4/monitor/monitor.js session.json csv
node scripts/p4/monitor/monitor.js project/evidence/p4-bsp/50/reproduction/final-default-uart-live-check.log samples > wake.csv
```

命令行遇到坏帧、未完成轮次或超时返回非零，保留已解析结果并将错误写到标准错误。`samples` 仅输出真实逐点数据。回放原始日志会新建 PC 会话 UUID，重新打开 JSON 保留原 ID。

## 2. 现场操作

关闭占用同一串口的终端和脚本，点击“选择 USB 串口”，选择板卡 UART0。串口使用 115200 8N1。启动时等待 `P4_UART_READY`，完整自检可能需要约 95 秒。面板不烧录、不切核、不主动复位。

1. 点击 `help`，用 `status` 查看自检。点击“探测 devices”查询 v1，旧固件可能回复 `ERR UNKNOWN_COMMAND`。仅收到 `P4_DEVICES v=1 ... experiment=1` 后开放实验。点击 `tasks`，展开“设备、任务与选中轮次”看策略、优先级、绑核和运行状态。预览发送 `echo P000` 至 `P009`，间隔约 100 ms。先停止 watch 和 timer 再开始测量。若在测量完成后才连接，可先点“查询”，再点“读取已有轮次”获取最近一次板端导出。
2. 选“空闲”或“突发 ×400 + 计算”。收到 `P4_EXP_START` 后，空闲不发送输入，突发等待 200 ms 后一次写入 `load <run> 000` 至 `399`，以 LF 结尾。浏览器保持前台。计算负载由固件启动，核号、工作量和优先级由固件决定。窗口内不轮询、不绘图。中止使用 `exp stop`，保留不完整结果。
3. `P4_EXP_DONE` 后自动发送 `exp export`，突发先补 LF。收到 `P4_EXP_END` 后发送 `echo recovered`，查看恢复回复。等待 START、DONE、END 和恢复回显的上限分别为 5、15、15 和 5 秒。超时、断线、复位时检查错误和原始记录，先保存会话再重连。断开只能停 PC 后续写入，板端是否停载需另行确认。
4. #54 用 A、B、C 核对同核和跨核恢复。三轮空闲和三轮突发是可选压力对照。每轮检查 10 ms、1000 个计划点、观测核 CPU0、实际 ISR 和消费者核（A 为 0/0，B 为 1/1，C 为 1/0），对照同一计算配置。换固件前保存 JSON 和两种 CSV，记录各自固件哈希。过载与中止分列。不要把 `irq_target` 当作实测 ISR 核，或以组别推算核号。

#57 在「探测固件」收到 `I/O` 能力记录后开放。点「识别 TF 卡」查看板端识别结果，然后点「依次运行三组对照」，或分别运行空载、CPU、GDMA。每轮完整通过后才发下一轮；停止、失败或断线会中止后续对照。可在模式卡片点击「查看本轮」，或在历史下拉框选一轮查看回收结果、窗内校验量与事务。通常每轮 300 个 10 ms 采样点。对照区按同一次启动和同一块范围、采样参数与核号选择各模式最近的完整通过轮次。曲线共用 µs 纵轴，橙色标记跳点。校验吞吐以测量窗口内通过 CRC32 的字节计算，窗口结束后排空的字节单列。板端时间线以首个校验成功事务的读完成时刻为零点。

运行时可点“查询”或“停止”。等板端报告 `cancelled` 且队列排空后可重启。“超时演练”在板端屏蔽 SDMMC 完成通知，不等同于手动停止；结果单独标为 `timeout`。实板冷插卡后才运行读卡模式，卡槽保持只读。

旧 #51 仅在 `P4_UART_BENCH_READY` 后开放 `bench start` 和自动 `bench report`。steady 为 450 个 S 帧，每 20 ms 一个。burst 为一次写入 400 个 B 帧，等待 5.5 秒，补 LF 再逐个确认 20 个 R 帧。面板节奏与 [PowerShell 基准脚本](../uart-bench-check.ps1) 有差异。#51 无板端实验停止、计算或逐点导出。普通 `stop` 只用于观察和倒计时。

## 3. 记录与备用流程

“保存会话 JSON”含 `p4-monitor/1`、原始 RX 字节的 Base64、写入命令和完成记录（字节偏移、主机 ms）、配置、运行 ID、错误、样本与结果。重放会从原始字节和写入事件重新解析。“原始 RX”逐字节保存接收流，单独回放它可能缺少发送量。每次连接独立，内存最多保存 4 MiB RX，超过上限即关闭采集。切换文件、重新连接或关闭页面前保存数据。

结果 CSV 的 `run_id` 为 PC 会话和轮次，`board_run` 为 v1 固件运行号。`valid_per_s` 按板端窗口换算 v1 唯一帧或 #51 成功 echo（包括窗口内的恢复帧）。`pc_missing` 依据已记录的发送序号和接收位图或回显，发送量未知则留空。v1 计划时间为 `start_us + sample × 10000`，`x` 表示跳过。NOHZ 样本保留 ns，曲线和结果统一为 µs。板端百分位用最近秩复核，主机时间只记录写入或往返。空白或 `—` 表示未报告。

无面板时关闭浏览器串口，用 UTF-8 串口终端逐行输入 `help`、`devices`、`tasks`、`exp start idle`，等 DONE 后输入 `exp export`，等 END 后输入 `echo recovered`、`exp status`。必要时用 `exp stop` 中止。若有 [experiment.ps1](../experiment.ps1) 和匹配的 v1 固件，在 Windows PowerShell 中按实际端口和组别执行以下命令，保存带发送计数的原始记录。

```powershell
& scripts/p4/experiment.ps1 -Port COM5 -ResetBoard -Group A -Rounds 1 6>&1 | Out-File -Encoding utf8 group-A.log
```
