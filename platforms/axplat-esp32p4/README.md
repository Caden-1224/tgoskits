# ESP32-P4 裸机探针

`p4-hello` 在 HP CPU0 上验证片内 L2MEM 装载、`.bss` 清零和轮询 UART0，通过后输出 `P4_HELLO_OK`。`p4-clic` 在此基础上验证单个 SYSTIMER 中断。两者均不链接 ArceOS，不启用 CPU1、PSRAM，也不使用堆。板上的 UART0 波特率沿用 ROM／二级 bootloader 的 115200 8N1。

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
- **进入/返回/清除**：UNIT0 使用 40 MHz XTAL ÷ 2.5（16 MHz）；两次分别设置 2 ms 后的 one-shot alarm。第一次先以同等级阈值观察 10 ms，确认 SYSTIMER 和 CLIC 已挂起而 ISR 次数仍为零；降阈值后再观察 10 ms，确认返回到主程序、次数恰为 1、两处 pending 均清零。第二次重新布防、观察并确认次数恰为 2。观察期间 MIE 和 CLIC line 保持使能，不通过屏蔽掩盖重复进入。ISR 只保存它使用的临时寄存器、写 SYSTIMER W1C 清除设备电平、递增计数并 `mret`；串口输出在主程序执行。最后关闭中断和映射。其他 trap 不返回。此入口只用于裸机探针，不作为 ArceOS 通用 trap frame；不证明 1 kHz tick 或调度。

寄存器与修订差异依据：[ESP32-P4 TRM](https://www.espressif.com/sites/default/files/documentation/esp32-p4_technical_reference_manual_en.pdf) §2.9.2（pp. 132–137，CLIC）、§14.4.2（p. 1227，Matrix 映射）、§17（SYSTIMER）；ESP-IDF [`clic_reg.h`](https://github.com/espressif/esp-idf/blob/c5e7775/components/soc/esp32p4/include/soc/clic_reg.h)、[`interrupt_reg.h`](https://github.com/espressif/esp-idf/blob/c5e7775/components/soc/esp32p4/include/soc/interrupt_reg.h)、[`efuse_ll.h`](https://github.com/espressif/esp-idf/blob/c5e7775/components/hal/esp32p4/include/hal/efuse_ll.h)（只读芯片版本）、[`vectors_clic.S`](https://github.com/espressif/esp-idf/blob/c5e7775/components/riscv/vectors_clic.S)、[`systimer_ll.h`](https://github.com/espressif/esp-idf/blob/c5e7775/components/esp_hal_systimer/esp32p4/include/hal/systimer_ll.h)、[`systimer.c`](https://github.com/espressif/esp-idf/blob/c5e7775/components/esp_hw_support/port/esp32p4/systimer.c) 和 hw_ver3 的 [`hp_sys_clkrst_reg.h`](https://github.com/espressif/esp-idf/blob/c5e7775/components/soc/esp32p4/register/hw_ver3/soc/hp_sys_clkrst_reg.h)（时钟与复位）、[`interrupt_core0_reg.h`](https://github.com/espressif/esp-idf/blob/c5e7775/components/soc/esp32p4/register/hw_ver3/soc/interrupt_core0_reg.h)。

## 地址和启动契约

- v3.x 使用 `0x4ff80000..0x4ffa96b0`，避开 L2 cache 的最大分区和 ROM 保留缓冲区；旧版使用 `0x4ff00000..0x4ff296b0`。`.text`、`.rodata`、`.data`、`.bss`、16 KiB `.stack` 和剩余的 `.heap` 见 `p4-hello.map`。
- TCM `0x30100000..0x30102000`、HP MMIO `0x50000000..0x50100000`、LP MMIO `0x50110000..0x50130000` 不放置可加载段。UART0、TIMG0 和 LP_WDT 的寄存器只在平台层访问。
- 直启加载器通过片内 RAM 的非缓存别名复制 `.text/.rodata/.data`，同步后跳到 `_start`。ESP-IDF 从 `.flash.appdesc` 和 `.flash.entry` 建立两个 Flash 映射，并用 `_idf_start` 跳到同一个 RAM 入口。`_start` 保持中断关闭，设置启动栈，清 `.bss`；`p4-hello` 检查数据段及看门狗状态后才输出标记。`p4-clic` 检查看门狗和中断语义，不单独检查 `.data`。

依据：[ESP32-P4 TRM](https://www.espressif.com/sites/default/files/documentation/esp32-p4_technical_reference_manual_en.pdf) §9.3.1（L2MEM 别名）、§13.2（启动格式）、§19.2.2.4（Flash 启动保护）和 UART 寄存器章节；[ESP-IDF 的 SRAM/TCM 布局](https://github.com/espressif/esp-idf/blob/master/components/esp_system/ld/esp32p4/memory.ld.in)及[二级 bootloader 链接布局](https://github.com/espressif/esp-idf/blob/master/components/bootloader/subproject/main/ld/esp32p4/bootloader.memory.ld.in)。
