/*
 * CH340 USB-serial dongle, or an ESP32-C6 with its own USB port, on the Tab5's
 * USB-A port (USB 2.0 OTG controller), on top of Espressif's
 * usb_host_ch34x_vcp / usb_host_cdc_acm.
 *
 * Tasks: "usb_lib" runs the USB host library, "USB-CDC" (the driver's own)
 * runs the callbacks below, "lora_usb" opens, closes and reopens the dongle.
 */
#include "tab5_lora_serial.h"

#include <stdatomic.h>

#include "esp_check.h"
#include "esp_intr_alloc.h"
#include "esp_log.h"
#include "freertos/FreeRTOS.h"
#include "freertos/semphr.h"
#include "freertos/stream_buffer.h"
#include "freertos/task.h"
#include "tab5_display.h"
#include "usb/cdc_acm_host.h"
#include "usb/usb_host.h"
#include "usb/vcp_ch34x.h"

static const char *TAG = "lora_serial";

/* For when the reader is busy drawing. */
#define RX_BUFFER       32768
/* One USB packet of the CH340, see __wrap_usb_host_transfer_submit. */
#define IN_TRANSFER     32
#define OUT_TRANSFER    512
/* For devices that end their transfers properly. */
#define IN_TRANSFER_CDC 512
#define OPEN_WAIT_MS    500
#define RETRY_MS        500

#define DEVICE_ID(vid, pid) ((uint32_t)(vid) << 16 | (pid))
#define DONGLE_ID           DEVICE_ID(NANJING_QINHENG_MICROE_VID, CH340_PID_1)
/* USB Serial/JTAG of the ESP32-C6 and its relatives. */
#define ESPRESSIF_VID       0x303A
#define ESPRESSIF_JTAG_PID  0x1001
#define ESPRESSIF_ID        DEVICE_ID(ESPRESSIF_VID, ESPRESSIF_JTAG_PID)

static uint32_t baud_rate;
static StreamBufferHandle_t rx;
static TaskHandle_t dongle_task_handle;
/* Held while using or changing `dongle`, so it can't be closed during a
 * write. Checking whether it is set needs no lock. */
static SemaphoreHandle_t dongle_lock;
static _Atomic(cdc_acm_dev_hdl_t) dongle;
/* The open connection ended: unplugged, or its transfers stopped. */
static atomic_bool lost;
/* DEVICE_ID of what is plugged in, 0 = nothing. */
static atomic_uint attached;

/* A receive transfer ends when it is full or with a USB packet that isn't.
 * After a multiple of 32 bytes the CH340 sends no such packet, so a radio
 * packet of that size would be stuck until something else arrives. One USB
 * packet per transfer avoids that, but the CDC driver goes back to the size of
 * the allocated buffer, which is rounded up to a cache line: hence this, in
 * between by the linker's --wrap. The dongle is the only USB device in use. */
esp_err_t __real_usb_host_transfer_submit(usb_transfer_t *transfer);
esp_err_t __wrap_usb_host_transfer_submit(usb_transfer_t *transfer)
{
    if ((transfer->bEndpointAddress & 0x80) && transfer->num_bytes > IN_TRANSFER &&
        atomic_load(&attached) != ESPRESSIF_ID) {
        transfer->num_bytes = IN_TRANSFER;
    }
    return __real_usb_host_transfer_submit(transfer);
}

static void usb_lib_task(void *arg)
{
    while (1) {
        uint32_t flags;
        usb_host_lib_handle_events(portMAX_DELAY, &flags);
    }
}

static void on_new_device(usb_device_handle_t dev)
{
    const usb_device_desc_t *desc;
    if (usb_host_get_device_descriptor(dev, &desc) == ESP_OK) {
        ESP_LOGI(TAG, "USB device %04x:%04x attached", desc->idVendor, desc->idProduct);
        atomic_store(&attached, DEVICE_ID(desc->idVendor, desc->idProduct));
    }
}

static bool on_data(const uint8_t *data, size_t len, void *arg)
{
    const size_t kept = xStreamBufferSend(rx, data, len, 0);
    if (kept < len) {
        ESP_LOGW(TAG, "receive buffer full, %u bytes lost", (unsigned)(len - kept));
    }
    return true;
}

static void on_event(const cdc_acm_host_dev_event_data_t *event, void *arg)
{
    switch (event->type) {
    case CDC_ACM_HOST_ERROR:
        /* The driver doesn't restart a failed receive transfer, so the port
         * would stay silent; opening it again does. */
        ESP_LOGW(TAG, "USB transfer error %d", event->data.error);
        break;
    case CDC_ACM_HOST_DEVICE_DISCONNECTED:
        ESP_LOGI(TAG, "dongle unplugged");
        atomic_store(&attached, 0);
        break;
    default:
        return;
    }
    atomic_store(&lost, true);
    xTaskNotifyGive(dongle_task_handle);
}

static esp_err_t configure(cdc_acm_dev_hdl_t dev)
{
    const cdc_acm_line_coding_t line = {.dwDTERate = baud_rate, .bDataBits = 8};
    ESP_RETURN_ON_ERROR(cdc_acm_host_line_coding_set(dev, &line), TAG, "baud rate");
    /* As Linux does on open. */
    return cdc_acm_host_set_control_line_state(dev, true, true);
}

static void dongle_task(void *arg)
{
    cdc_acm_host_device_config_t cfg = {
        .connection_timeout_ms = OPEN_WAIT_MS,
        .out_buffer_size = OUT_TRANSFER,
        .in_buffer_size = IN_TRANSFER,
        .event_cb = on_event,
        .data_cb = on_data,
    };
    while (1) {
        ulTaskNotifyTake(pdTRUE, 0);
        atomic_store(&lost, false);
        cdc_acm_dev_hdl_t dev;
        const uint32_t id = atomic_load(&attached) == ESPRESSIF_ID ? ESPRESSIF_ID : DONGLE_ID;
        cfg.in_buffer_size = id == ESPRESSIF_ID ? IN_TRANSFER_CDC : IN_TRANSFER;
        esp_err_t err = id == ESPRESSIF_ID ? cdc_acm_host_open(ESPRESSIF_VID, ESPRESSIF_JTAG_PID, 0, &cfg, &dev)
                                           : ch34x_vcp_open(CH340_PID_1, 0, &cfg, &dev);
        if (err != ESP_OK) {
            usb_host_lib_info_t info;
            if (usb_host_lib_info(&info) == ESP_OK && info.num_devices == 0) {
                atomic_store(&attached, 0);
            }
            if (err != ESP_ERR_NOT_FOUND) {
                ESP_LOGW(TAG, "open: %s", esp_err_to_name(err));
                vTaskDelay(pdMS_TO_TICKS(RETRY_MS));
            }
            continue;
        }
        err = configure(dev);
        if (err == ESP_OK) {
            atomic_store(&attached, id);
            xSemaphoreTake(dongle_lock, portMAX_DELAY);
            dongle = dev;
            xSemaphoreGive(dongle_lock);
            ESP_LOGI(TAG, "dongle connected, %lu baud", (unsigned long)baud_rate);
            while (!atomic_load(&lost)) {
                ulTaskNotifyTake(pdTRUE, portMAX_DELAY);
            }
            xSemaphoreTake(dongle_lock, portMAX_DELAY);
            dongle = NULL;
            xSemaphoreGive(dongle_lock);
        } else {
            ESP_LOGW(TAG, "setup: %s", esp_err_to_name(err));
        }
        cdc_acm_host_close(dev);
        vTaskDelay(pdMS_TO_TICKS(RETRY_MS));
    }
}

esp_err_t lora_serial_start(uint32_t baud)
{
    ESP_RETURN_ON_FALSE(!rx, ESP_ERR_INVALID_STATE, TAG, "already started");
    baud_rate = baud;
    rx = xStreamBufferCreate(RX_BUFFER, 1);
    dongle_lock = xSemaphoreCreateMutex();
    ESP_RETURN_ON_FALSE(rx && dongle_lock, ESP_ERR_NO_MEM, TAG, "buffers");

    /* The default controller on the P4 is the high-speed one, USB-A here. */
    const usb_host_config_t host = {.intr_flags = ESP_INTR_FLAG_LEVEL1};
    ESP_RETURN_ON_ERROR(usb_host_install(&host), TAG, "usb host");
    const cdc_acm_host_driver_config_t driver = {
        .driver_task_stack_size = 4096,
        .driver_task_priority = 10,
        .xCoreID = 0,
        .new_dev_cb = on_new_device,
    };
    ESP_RETURN_ON_ERROR(cdc_acm_host_install(&driver), TAG, "cdc-acm driver");
    /* Events are only handled from here on, so no device is missed above. */
    ESP_RETURN_ON_FALSE(xTaskCreate(usb_lib_task, "usb_lib", 4096, NULL, 10, NULL) == pdPASS &&
                        xTaskCreate(dongle_task, "lora_usb", 4096, NULL, 5, &dongle_task_handle) == pdPASS,
                        ESP_ERR_NO_MEM, TAG, "tasks");
    return tab5_usb5v_power(true);
}

lora_serial_state_t lora_serial_state(uint16_t *vid, uint16_t *pid)
{
    const uint32_t id = atomic_load(&attached);
    *vid = id >> 16;
    *pid = id & 0xFFFF;
    if (dongle && !atomic_load(&lost)) {
        return LORA_SERIAL_CONNECTED;
    }
    return id ? LORA_SERIAL_ATTACHED : LORA_SERIAL_EMPTY;
}

size_t lora_serial_read(uint8_t *buf, size_t cap, uint32_t timeout_ms)
{
    return xStreamBufferReceive(rx, buf, cap, pdMS_TO_TICKS(timeout_ms));
}

esp_err_t lora_serial_write(const uint8_t *buf, size_t len, uint32_t timeout_ms)
{
    if (xSemaphoreTake(dongle_lock, pdMS_TO_TICKS(timeout_ms)) != pdTRUE) {
        return ESP_ERR_TIMEOUT;
    }
    esp_err_t err = ESP_ERR_INVALID_STATE;
    if (dongle && !atomic_load(&lost)) {
        do {
            const size_t n = len < OUT_TRANSFER ? len : OUT_TRANSFER;
            err = cdc_acm_host_data_tx_blocking(dongle, buf, n, timeout_ms);
            buf += n;
            len -= n;
        } while (err == ESP_OK && len > 0);
    }
    xSemaphoreGive(dongle_lock);
    return err;
}

esp_err_t lora_serial_lines(bool dtr, bool rts)
{
    if (xSemaphoreTake(dongle_lock, pdMS_TO_TICKS(500)) != pdTRUE) {
        return ESP_ERR_TIMEOUT;
    }
    const esp_err_t err = dongle && !atomic_load(&lost) ? cdc_acm_host_set_control_line_state(dongle, dtr, rts)
                                                        : ESP_ERR_INVALID_STATE;
    xSemaphoreGive(dongle_lock);
    return err;
}
