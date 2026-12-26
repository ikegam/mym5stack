/*
 * RX8130CE real-time clock at I2C 0x32 on the internal bus. Register use
 * follows m5stack/M5Tab5-UserDemo (rx8130.cpp).
 */
#include "tab5_display.h"

#include <string.h>

#include "driver/i2c_master.h"
#include "esp_check.h"

static const char *TAG = "tab5_rtc";

#define TIMEOUT_MS   50
#define REG_TIME     0x10
#define REG_FLAG     0x1D
#define FLAG_VLF     (1 << 1) /* supply was lost, contents invalid */
#define REG_CTRL0    0x1E
#define CTRL0_STOP   (1 << 6)
#define REG_CTRL1    0x1F
#define CTRL1_BACKUP (3 << 4) /* switch to and charge the backup supply */
/* The chip's four bytes of RAM mark a time written here: M5Stack's demo
 * stores another month numbering and maybe local time. */
#define REG_RAM      0x20
static const uint8_t mark[4] = {'U', 'T', 'C', '1'};

static i2c_master_dev_handle_t rtc;

static esp_err_t read_regs(uint8_t reg, uint8_t *val, size_t len)
{
    return i2c_master_transmit_receive(rtc, &reg, 1, val, len, TIMEOUT_MS);
}

static esp_err_t write_regs(uint8_t reg, const uint8_t *val, size_t len)
{
    uint8_t b[8] = {reg};
    ESP_RETURN_ON_FALSE(len < sizeof(b), ESP_ERR_INVALID_SIZE, TAG, "too long");
    memcpy(b + 1, val, len);
    return i2c_master_transmit(rtc, b, 1 + len, TIMEOUT_MS);
}

static esp_err_t change_bits(uint8_t reg, uint8_t clear, uint8_t set)
{
    uint8_t v;
    ESP_RETURN_ON_ERROR(read_regs(reg, &v, 1), TAG, "read %02x", reg);
    v = (v & ~clear) | set;
    return write_regs(reg, &v, 1);
}

static esp_err_t open_rtc(void)
{
    if (rtc) {
        return ESP_OK;
    }
    void *bus;
    ESP_RETURN_ON_ERROR(tab5_i2c_bus(&bus), TAG, "i2c");
    const i2c_device_config_t cfg = {
        .dev_addr_length = I2C_ADDR_BIT_LEN_7,
        .device_address = 0x32,
        .scl_speed_hz = 400000,
    };
    return i2c_master_bus_add_device(bus, &cfg, &rtc);
}

esp_err_t tab5_rtc_read(uint8_t time[7])
{
    ESP_RETURN_ON_ERROR(open_rtc(), TAG, "rtc");
    uint8_t flag, ram[sizeof(mark)];
    ESP_RETURN_ON_ERROR(read_regs(REG_FLAG, &flag, 1), TAG, "flag");
    ESP_RETURN_ON_ERROR(read_regs(REG_RAM, ram, sizeof(ram)), TAG, "ram");
    if ((flag & FLAG_VLF) || memcmp(ram, mark, sizeof(mark)) != 0) {
        return ESP_ERR_INVALID_STATE;
    }
    return read_regs(REG_TIME, time, 7);
}

esp_err_t tab5_rtc_write(const uint8_t time[7])
{
    ESP_RETURN_ON_ERROR(open_rtc(), TAG, "rtc");
    ESP_RETURN_ON_ERROR(change_bits(REG_CTRL1, 0, CTRL1_BACKUP), TAG, "backup");
    ESP_RETURN_ON_ERROR(change_bits(REG_CTRL0, 0, CTRL0_STOP), TAG, "stop");
    const esp_err_t err = write_regs(REG_TIME, time, 7);
    /* Start it again even if that failed. */
    ESP_RETURN_ON_ERROR(change_bits(REG_CTRL0, CTRL0_STOP, 0), TAG, "start");
    ESP_RETURN_ON_ERROR(err, TAG, "time");
    ESP_RETURN_ON_ERROR(change_bits(REG_FLAG, FLAG_VLF, 0), TAG, "flag");
    return write_regs(REG_RAM, mark, sizeof(mark));
}
