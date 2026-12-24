/*
 * M5Stack Tab5 Keyboard (A164) on ExtPort1: I2C 0x6D, SDA G0 / SCL G1, used
 * in character mode. Register map from m5stack/M5Unit-KEYBOARD
 * (unit_Tab5Keyboard.hpp): 0x10 = mode (2 = character), 0x40 = length of
 * the next event (modifier byte + UTF-8 chars), 0x50.. = the event.
 *
 * Uses the new i2c_master driver like the rest of this component; IDF
 * aborts if it is mixed with the legacy driver esp-idf-hal's I2cDriver uses.
 */
#include "tab5_display.h"

#include "driver/i2c_master.h"
#include "esp_check.h"
#include "esp_log.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"

static const char *TAG = "tab5_keyboard";

#define KB_PORT      0
#define KB_SDA       0
#define KB_SCL       1
#define KB_ADDR      0x6D
#define REG_EVENT_NUM 0x02
#define REG_MODE     0x10
#define REG_CHAR_LEN 0x40
#define REG_CHAR     0x50
#define MODE_CHAR    2
#define TIMEOUT_MS   20

static i2c_master_bus_handle_t kb_bus;
static i2c_master_dev_handle_t kb;

static esp_err_t write_reg(uint8_t reg, uint8_t val)
{
    const uint8_t b[2] = {reg, val};
    return i2c_master_transmit(kb, b, 2, TIMEOUT_MS);
}

esp_err_t tab5_keyboard_init(void)
{
    if (!kb_bus) {
        const i2c_master_bus_config_t cfg = {
            .i2c_port = KB_PORT,
            .sda_io_num = KB_SDA,
            .scl_io_num = KB_SCL,
            .clk_source = I2C_CLK_SRC_DEFAULT,
            .flags.enable_internal_pullup = true,
        };
        ESP_RETURN_ON_ERROR(i2c_new_master_bus(&cfg, &kb_bus), TAG, "bus");
    }
    static bool ext5v_tried;
    if (i2c_master_probe(kb_bus, KB_ADDR, 50) != ESP_OK) {
        /* The connector's 5 V may be switched off (EXT5V_EN); try once with it on. */
        ESP_RETURN_ON_FALSE(!ext5v_tried, ESP_ERR_NOT_FOUND, TAG, "no keyboard at 0x%02x", KB_ADDR);
        ext5v_tried = true;
        ESP_LOGI(TAG, "no keyboard at 0x%02x, enabling EXT5V and retrying", KB_ADDR);
        tab5_ext5v_power(true);
        vTaskDelay(pdMS_TO_TICKS(500));
        ESP_RETURN_ON_FALSE(i2c_master_probe(kb_bus, KB_ADDR, 50) == ESP_OK, ESP_ERR_NOT_FOUND, TAG,
                            "no keyboard at 0x%02x", KB_ADDR);
    }
    if (!kb) {
        const i2c_device_config_t dev = {
            .dev_addr_length = I2C_ADDR_BIT_LEN_7,
            .device_address = KB_ADDR,
            .scl_speed_hz = 400000,
        };
        ESP_RETURN_ON_ERROR(i2c_master_bus_add_device(kb_bus, &dev, &kb), TAG, "device");
    }
    ESP_RETURN_ON_ERROR(write_reg(REG_MODE, MODE_CHAR), TAG, "character mode");
    /* Drop anything queued before we started. Clearing EVENT_NUM alone left
     * two stray '$' events behind on real hardware, so also read them out. */
    write_reg(REG_EVENT_NUM, 0);
    vTaskDelay(pdMS_TO_TICKS(20));
    uint8_t mod;
    char junk[10];
    int dropped = 0;
    while (dropped < 32 && tab5_keyboard_read(&mod, junk, sizeof(junk)) > 0) {
        dropped++;
    }
    ESP_LOGI(TAG, "keyboard ready (character mode), dropped %d stale events", dropped);
    return ESP_OK;
}

int tab5_keyboard_read(uint8_t *modifier, char *buf, int cap)
{
    if (!kb) {
        return -1;
    }
    uint8_t reg = REG_CHAR_LEN, len = 0;
    if (i2c_master_transmit_receive(kb, &reg, 1, &len, 1, TIMEOUT_MS) != ESP_OK) {
        return -1;
    }
    if (len == 0) {
        return 0;
    }
    uint8_t ev[10];
    if (len > sizeof(ev)) {
        len = sizeof(ev);
    }
    reg = REG_CHAR;
    if (i2c_master_transmit_receive(kb, &reg, 1, ev, len, TIMEOUT_MS) != ESP_OK) {
        return -1;
    }
    *modifier = ev[0];
    int n = len - 1;
    if (n > cap) {
        n = cap;
    }
    for (int i = 0; i < n; i++) {
        buf[i] = (char)ev[1 + i];
    }
    return n;
}
