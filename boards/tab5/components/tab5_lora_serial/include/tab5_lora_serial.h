#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#include "esp_err.h"

#ifdef __cplusplus
extern "C" {
#endif

typedef enum {
    LORA_SERIAL_EMPTY = 0,     /* nothing plugged in */
    LORA_SERIAL_ATTACHED = 1,  /* a device is there, but not (yet) usable */
    LORA_SERIAL_CONNECTED = 2, /* dongle open, baud rate set */
} lora_serial_state_t;

/* Starts the USB host on the USB-A port, turns on its 5 V, and keeps a CH340
 * (1a86:7523) open at `baud` 8N1 from then on, across unplugging. Call once. */
esp_err_t lora_serial_start(uint32_t baud);

/* Also gives the attached device's IDs, 0 if none. */
lora_serial_state_t lora_serial_state(uint16_t *vid, uint16_t *pid);

/* Waits up to timeout_ms for received bytes and returns how many were put in
 * buf, 0 if none came. One reading task only. */
size_t lora_serial_read(uint8_t *buf, size_t cap, uint32_t timeout_ms);

/* ESP_ERR_INVALID_STATE while no dongle is connected. */
esp_err_t lora_serial_write(const uint8_t *buf, size_t len, uint32_t timeout_ms);

/* DTR and RTS, with which an ESP32 on USB is reset. */
esp_err_t lora_serial_lines(bool dtr, bool rts);

#ifdef __cplusplus
}
#endif
