#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#include "esp_err.h"

#ifdef __cplusplus
extern "C" {
#endif

#define TAB5_LCD_W 720
#define TAB5_LCD_H 1280

typedef enum {
    TAB5_LCD_UNKNOWN = 0,
    TAB5_LCD_ILI9881C = 1,
    TAB5_LCD_ST7123 = 2,
    TAB5_LCD_ST7121 = 3,
} tab5_lcd_t;

/* Shared I2C master bus (port 1, SDA 31 / SCL 32). */
esp_err_t tab5_i2c_bus(void **bus);

/* Powers up and initializes the panel; returns its RGB565 frame buffer
 * (TAB5_LCD_W x TAB5_LCD_H, in PSRAM). The backlight starts off. */
esp_err_t tab5_display_init(void **fb, tab5_lcd_t *variant);

/* Makes rows y0..y1 of the frame buffer visible (cache write-back). */
esp_err_t tab5_display_flush(int y0, int y1);

esp_err_t tab5_display_brightness(int percent);

/* Touch panel matching the probed LCD variant; call after tab5_display_init(). */
esp_err_t tab5_touch_init(void);

/* Current touch point, if the screen is being touched. */
bool tab5_touch_read(uint16_t *x, uint16_t *y);

/* Powers the ESP32-C6 WiFi co-processor (IO expander 2, pin 0). The first
 * call resets that expander, which interrupts tab5_usb5v_power()'s 5 V. */
esp_err_t tab5_wifi_power(bool on);

/* 5 V on the USB-A port (IO expander 2, pin 3). */
esp_err_t tab5_usb5v_power(bool on);

/* 5 V on Port A and the expansion connectors (IO expander 1, pin 2). */
esp_err_t tab5_ext5v_power(bool on);

/* RTC (RX8130): registers 0x10..0x16 = second, minute, hour, weekday bit,
 * day, month, year in BCD. Reading gives ESP_ERR_INVALID_STATE unless
 * tab5_rtc_write() set the time and the backup supply has lasted since. */
esp_err_t tab5_rtc_read(uint8_t time[7]);
esp_err_t tab5_rtc_write(const uint8_t time[7]);

/* Accelerometer (BMI270). Readings are in the chip's own axes, 16384 per g:
 * with the screen facing you and the panel's native top edge up, x points
 * left, y up and z away from you. */
esp_err_t tab5_imu_init(void);
esp_err_t tab5_imu_accel(int16_t xyz[3]);

/* Tab5 Keyboard on ExtPort1 (I2C 0x6D, SDA G0 / SCL G1) in character mode.
 * ESP_ERR_NOT_FOUND when it is not attached. */
esp_err_t tab5_keyboard_init(void);

/* Next key event: its UTF-8 characters into buf (up to cap bytes) and the
 * modifier byte. Returns the character count, 0 when nothing is queued,
 * -1 on a bus error. */
int tab5_keyboard_read(uint8_t *modifier, char *buf, int cap);

#ifdef __cplusplus
}
#endif
