# ESP32-P4 摄像头 V1

独立 ESP-IDF 示例，不链接 ArceOS。通过 `esp_video` / `esp_cam_sensor` 采集 OV5647 的 800×800 RAW8，ISP 转为 RGB565，跳过前 60 帧后用硬件 JPEG 编码，经 UART0 发送一张图片。不使用网络、显示或 SD 卡。

## 接线与构建

实测硬件为 Waveshare ESP32-P4-WIFI6-DEV-KIT、ESP32-P4 v3.2、16 MB Flash、32 MB PSRAM。断电后用匹配的 15 针 FPC 接板上的 **CSI（J4）**，不要接 DSI；按连接器和模块的标记确认排线触点方向再上电。按[微雪原理图第 1 页](https://files.waveshare.net/wiki/ESP32-P4-WIFI6-DEV-KIT/ESP32-P4-WIFI6-DEV-KIT.pdf)，SCCB SDA=GPIO7、SCL=GPIO8，速率 100 kHz；CSI_IO0 板上拉高、CSI_IO1 未装上拉，不另配 RESET/PWDN。用 CH343 的 USB 口连接主机。

安装 [ESP-IDF v6.1.1](https://github.com/espressif/esp-idf/releases/tag/v6.1.1) 的 ESP32-P4 工具链，激活 `export.sh`，在本目录运行：

```bash
idf.py set-target esp32p4
idf.py merge-bin
```

## 烧录、取图和恢复

**烧录会覆盖启动镜像。** 先保留原镜像；下例以 WSL + Windows 的 `espflash` 4.7 和 COM5 为例。原生 Linux 把 `COM5` 换成实际串口，`espflash.exe` 换成 `espflash`，直接传文件路径。

```bash
ESPFLASH='/mnt/c/Users/<用户名>/.local/bin/espflash.exe'
"$ESPFLASH" board-info --port COM5 --skip-update-check
"$ESPFLASH" read-flash --chip esp32p4 --port COM5 --baud 460800 --block-size 0x800 \
    --non-interactive --skip-update-check 0x0 0x1000000 "$(wslpath -w "$PWD/before-camera.bin")"
# 确认备份读取成功、大小为 16 MiB，且板卡为 v3.1+、16 MB Flash、未启用安全启动或闪存加密，再继续。
"$ESPFLASH" write-bin --chip esp32p4 --port COM5 --baud 460800 --non-interactive \
    --skip-update-check 0x0 "$(wslpath -w "$PWD/build/merged-binary.bin")"
capture=$(mktemp -d camera-capture.XXXXXX)
"$ESPFLASH" monitor --chip esp32p4 --port COM5 --monitor-baud 115200 --non-interactive \
    --no-addresses --skip-update-check | tee "$capture/serial.log"
# 看到 P4_CAMERA_V1_OK 后按 Ctrl+C 结束监控。
python3 extract_jpeg.py "$capture/serial.log" "$capture/frame.jpg"
```

监控会复位板卡。如果检测不到 `PID=0x5647`，先断电检查 CSI 接口和排线。对准有纹理的、光照充足且不含个人信息的物体，再打开 `frame.jpg` 确认物体可辨认；`P4_CAMERA_V1_OK` 和长度/CRC32 只验证传输，不验证画面质量。串口中的 `exposure_q4_lines` 和 `gain_q4` 分别以 1/16 行和 1/16 倍为单位，是编码前读取的传感器寄存器快照，不是绑定到该帧的曝光元数据。

恢复原启动镜像时，用同一条 `write-bin ... 0x0` 命令写入 `before-camera.bin`。若恢复的是本项目的 [ArceOS ROM 直启调度镜像](../../README.md#arceos-fifo-调度仅-v3x-rom-直启)，写回后从仓库根目录运行 `P4_PROBE=sched ESPFLASH="$ESPFLASH" scripts/p4/hello.sh check COM5` 验证启动及调度，不只匹配成功标记。
