#include <fcntl.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/time.h>
#include <unistd.h>

#include "driver/jpeg_encode.h"
#include "esp_log.h"
#include "esp_rom_crc.h"
#include "esp_video_device.h"
#include "esp_video_init.h"
#include "esp_video_ioctl.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "mbedtls/base64.h"

static const char *TAG = "camera_v1";

enum { BUFFER_COUNT = 2, WARMUP_FRAMES = 60 };

static void checked(int result, const char *operation)
{
    if (result < 0) {
        perror(operation);
        abort();
    }
}

static bool read_sensor_reg(int fd, uint32_t address, uint8_t *value)
{
    esp_cam_sensor_reg_val_t reg = { .regaddr = address };
    struct v4l2_ext_control control = {
        .id = ESP_CAM_SENSOR_IOC_G_REG, .size = sizeof(reg), .p_u8 = (uint8_t *)&reg,
    };
    struct v4l2_ext_controls controls = {
        .ctrl_class = V4L2_CTRL_CLASS_ESP_CAM_IOCTL, .count = 1, .controls = &control,
    };
    if (ioctl(fd, VIDIOC_G_EXT_CTRLS, &controls) != 0) {
        return false;
    }
    *value = reg.value;
    return true;
}

static void log_ov5647_exposure(int fd)
{
    // OV5647 has no V4L2 exposure/gain getter; snapshot its AEC/AGC registers.
    uint8_t mode, exp_h, exp_m, exp_l, gain_h, gain_l;
    if (read_sensor_reg(fd, 0x3503, &mode) &&
        read_sensor_reg(fd, 0x3500, &exp_h) && read_sensor_reg(fd, 0x3501, &exp_m) &&
        read_sensor_reg(fd, 0x3502, &exp_l) &&
        read_sensor_reg(fd, 0x350a, &gain_h) && read_sensor_reg(fd, 0x350b, &gain_l)) {
        ESP_LOGI(TAG, "OV5647 aec=%s agc=%s exposure_q4_lines=%u gain_q4=%u",
                 mode & 1 ? "manual" : "auto", mode & 2 ? "manual" : "auto",
                 ((unsigned)(exp_h & 0x0f) << 16) | ((unsigned)exp_m << 8) | exp_l,
                 ((unsigned)(gain_h & 0x03) << 8) | gain_l);
    } else {
        ESP_LOGW(TAG, "OV5647 exposure/gain register read failed");
    }
}

static void send_jpeg(const uint8_t *jpeg, uint32_t size)
{
    printf("JPEG_BEGIN bytes=%" PRIu32 " crc32=%08" PRIx32 "\n", size, esp_rom_crc32_le(0, jpeg, size));
    enum { CHUNK_BYTES = 48, BURST_CHUNKS = 32 };
    for (uint32_t offset = 0; offset < size; offset += CHUNK_BYTES) {
        size_t len = size - offset < CHUNK_BYTES ? size - offset : CHUNK_BYTES;
        uint8_t line[4 * (CHUNK_BYTES / 3) + 1];
        size_t encoded;
        ESP_ERROR_CHECK(mbedtls_base64_encode(line, sizeof(line), &encoded, jpeg + offset, len) == 0
                        ? ESP_OK : ESP_FAIL);
        printf("JPEG_DATA %.*s\n", (int)encoded, (const char *)line);
        // The polling console can keep the idle task off CPU for an entire large frame.
        if ((offset + CHUNK_BYTES) % (CHUNK_BYTES * BURST_CHUNKS) == 0) {
            vTaskDelay(1);
        }
    }
    puts("P4_CAMERA_V1_OK");
}

void app_main(void)
{
    // Waveshare ESP32-P4-WIFI6-DEV-KIT: GPIO7/8 are SCCB; CSI_IO0 is pulled high, CSI_IO1 is NC.
    static const esp_video_init_csi_config_t csi = {
        .sccb_config = {
            .init_sccb = true,
            .i2c_config = { .port = 0, .sda_pin = 7, .scl_pin = 8 },
            .freq = 100000,
        },
        .reset_pin = -1,
        .pwdn_pin = -1,
    };
    const esp_video_init_config_t config = { .csi = &csi };
    esp_err_t init = esp_video_init_with_flags(&config, ESP_VIDEO_INIT_FLAGS_MIPI_CSI | ESP_VIDEO_INIT_FLAGS_ISP);
    if (init != ESP_OK) {
        ESP_LOGE(TAG, "P4_CAMERA_V1_FAILED: camera init: %s", esp_err_to_name(init));
        return;
    }

    int fd = open(ESP_VIDEO_MIPI_CSI_DEVICE_NAME, O_RDWR);
    checked(fd, "open CSI");
    int type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
    struct v4l2_format fmt = { .type = type };
    checked(ioctl(fd, VIDIOC_G_FMT, &fmt), "VIDIOC_G_FMT");
    fmt.fmt.pix.pixelformat = V4L2_PIX_FMT_RGB565;
    checked(ioctl(fd, VIDIOC_S_FMT, &fmt), "VIDIOC_S_FMT (RGB565)");
    checked(ioctl(fd, VIDIOC_G_FMT, &fmt), "VIDIOC_G_FMT (RGB565)");
    uint32_t width = fmt.fmt.pix.width;
    uint32_t height = fmt.fmt.pix.height;
    ESP_ERROR_CHECK(fmt.fmt.pix.pixelformat == V4L2_PIX_FMT_RGB565 && width && height ? ESP_OK : ESP_FAIL);
    uint32_t raw_size = width * height * 2;
    ESP_LOGI(TAG, "CSI RGB565 %" PRIu32 "x%" PRIu32, width, height);

    struct timeval timeout = { .tv_sec = 2 };
    checked(ioctl(fd, VIDIOC_S_DQBUF_TIMEOUT, &timeout), "VIDIOC_S_DQBUF_TIMEOUT");
    struct v4l2_requestbuffers req = { .count = BUFFER_COUNT, .type = type, .memory = V4L2_MEMORY_MMAP };
    checked(ioctl(fd, VIDIOC_REQBUFS, &req), "VIDIOC_REQBUFS");
    ESP_ERROR_CHECK(req.count == BUFFER_COUNT ? ESP_OK : ESP_FAIL);
    const uint8_t *frames[BUFFER_COUNT];
    for (unsigned i = 0; i < BUFFER_COUNT; ++i) {
        struct v4l2_buffer buf = { .type = type, .memory = req.memory, .index = i };
        checked(ioctl(fd, VIDIOC_QUERYBUF, &buf), "VIDIOC_QUERYBUF");
        frames[i] = mmap(NULL, buf.length, PROT_READ | PROT_WRITE, MAP_SHARED, fd, buf.m.offset);
        ESP_ERROR_CHECK(frames[i] && frames[i] != MAP_FAILED && buf.length >= raw_size ? ESP_OK : ESP_FAIL);
        checked(ioctl(fd, VIDIOC_QBUF, &buf), "VIDIOC_QBUF");
    }

    jpeg_encoder_handle_t encoder;
    const jpeg_encode_engine_cfg_t engine = { .timeout_ms = 1000 };
    ESP_ERROR_CHECK(jpeg_new_encoder_engine(&engine, &encoder));
    const jpeg_encode_memory_alloc_cfg_t memory = { .buffer_direction = JPEG_ENC_ALLOC_OUTPUT_BUFFER };
    size_t capacity;
    uint8_t *jpeg = jpeg_alloc_encoder_mem(raw_size, &memory, &capacity);
    ESP_ERROR_CHECK(jpeg ? ESP_OK : ESP_ERR_NO_MEM);
    const jpeg_encode_cfg_t encoding = {
        .width = width, .height = height, .src_type = JPEG_ENCODE_IN_FORMAT_RGB565,
        .sub_sample = JPEG_DOWN_SAMPLING_YUV420, .image_quality = 75,
    };

    checked(ioctl(fd, VIDIOC_STREAMON, &type), "VIDIOC_STREAMON");
    uint32_t size = 0;
    for (unsigned i = 0; i <= WARMUP_FRAMES; ++i) {
        struct v4l2_buffer buf = { .type = type, .memory = req.memory };
        checked(ioctl(fd, VIDIOC_DQBUF, &buf), "VIDIOC_DQBUF");
        if (i == WARMUP_FRAMES) {
            ESP_ERROR_CHECK((buf.flags & V4L2_BUF_FLAG_DONE) && !(buf.flags & V4L2_BUF_FLAG_ERROR)
                            && buf.index < BUFFER_COUNT && buf.bytesused == raw_size ? ESP_OK : ESP_FAIL);
            log_ov5647_exposure(fd);
            ESP_ERROR_CHECK(jpeg_encoder_process(encoder, &encoding, frames[buf.index], buf.bytesused,
                                                 jpeg, capacity, &size));
        }
        checked(ioctl(fd, VIDIOC_QBUF, &buf), "VIDIOC_QBUF");
    }
    checked(ioctl(fd, VIDIOC_STREAMOFF, &type), "VIDIOC_STREAMOFF");
    checked(close(fd), "close CSI");
    ESP_ERROR_CHECK(jpeg_del_encoder_engine(encoder));
    send_jpeg(jpeg, size);
    free(jpeg);
}
