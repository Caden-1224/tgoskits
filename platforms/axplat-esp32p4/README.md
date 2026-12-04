# ESP32-P4 裸机启动探针

本探针在 HP CPU0 上验证片内 L2MEM 装载、`.bss` 清零和轮询 UART0。通过后输出 `P4_HELLO_OK`。不链接 ArceOS，不启用 CLIC、定时器、CPU1、PSRAM，也不使用堆。板上的 UART0 波特率沿用 ROM／二级 bootloader 的 115200 8N1。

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

## 地址和启动契约

- v3.x 使用 `0x4ff80000..0x4ffa96b0`，避开 L2 cache 的最大分区和 ROM 保留缓冲区；旧版使用 `0x4ff00000..0x4ff296b0`。`.text`、`.rodata`、`.data`、`.bss`、16 KiB `.stack` 和剩余的 `.heap` 见 `p4-hello.map`。
- TCM `0x30100000..0x30102000`、HP MMIO `0x50000000..0x50100000`、LP MMIO `0x50110000..0x50130000` 不放置可加载段。UART0、TIMG0 和 LP_WDT 的寄存器只在平台层访问。
- 直启加载器通过片内 RAM 的非缓存别名复制 `.text/.rodata/.data`，同步后跳到 `_start`。ESP-IDF 从 `.flash.appdesc` 和 `.flash.entry` 建立两个 Flash 映射，并用 `_idf_start` 跳到同一个 RAM 入口。`_start` 保持中断关闭，设置启动栈，清 `.bss`；应用检查数据段及看门狗状态后才输出标记。

依据：[ESP32-P4 TRM](https://www.espressif.com/sites/default/files/documentation/esp32-p4_technical_reference_manual_en.pdf) §9.3.1（L2MEM 别名）、§13.2（启动格式）、§19.2.2.4（Flash 启动保护）和 UART 寄存器章节；[ESP-IDF 的 SRAM/TCM 布局](https://github.com/espressif/esp-idf/blob/master/components/esp_system/ld/esp32p4/memory.ld.in)及[二级 bootloader 链接布局](https://github.com/espressif/esp-idf/blob/master/components/bootloader/subproject/main/ld/esp32p4/bootloader.memory.ld.in)。
