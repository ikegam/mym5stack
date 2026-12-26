/*
 * Accelerometer of the BMI270 at I2C 0x68 on the internal bus. The chip
 * gives no readings until a configuration has been uploaded after power-on.
 * Registers follow Bosch's BMI270 datasheet.
 */
#include "tab5_display.h"

#include <string.h>

#include "driver/i2c_master.h"
#include "esp_check.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"

#include "bmi270_config.h"

static const char *TAG = "tab5_imu";

#define TIMEOUT_MS      50
#define REG_CHIP_ID     0x00
#define CHIP_ID         0x24
#define REG_ACC_DATA    0x0C /* x, y, z, 16 bits each, low byte first */
#define REG_STATUS      0x21
#define STATUS_READY    1
#define REG_ACC_CONF    0x40
#define ACC_CONF_100HZ  0xA8
#define REG_ACC_RANGE   0x41
#define ACC_RANGE_2G    0
#define REG_INIT_CTRL   0x59
#define REG_INIT_ADDR   0x5B
#define REG_INIT_DATA   0x5E
#define REG_PWR_CONF    0x7C
#define REG_PWR_CTRL    0x7D
#define PWR_CTRL_ACC    (1 << 2)
#define REG_CMD         0x7E
#define CMD_SOFT_RESET  0xB6

static i2c_master_dev_handle_t imu;

static esp_err_t read_regs(uint8_t reg, uint8_t *val, size_t len)
{
    return i2c_master_transmit_receive(imu, &reg, 1, val, len, TIMEOUT_MS);
}

static esp_err_t write_reg(uint8_t reg, uint8_t val)
{
    const uint8_t b[2] = {reg, val};
    return i2c_master_transmit(imu, b, 2, TIMEOUT_MS);
}

static esp_err_t upload_config(void)
{
    static uint8_t b[1 + sizeof(bmi270_config)] = {REG_INIT_DATA};
    memcpy(b + 1, bmi270_config, sizeof(bmi270_config));
    const uint8_t start[3] = {REG_INIT_ADDR, 0, 0};
    ESP_RETURN_ON_ERROR(write_reg(REG_INIT_CTRL, 0), TAG, "init start");
    ESP_RETURN_ON_ERROR(i2c_master_transmit(imu, start, sizeof(start), TIMEOUT_MS), TAG, "init address");
    ESP_RETURN_ON_ERROR(i2c_master_transmit(imu, b, sizeof(b), TIMEOUT_MS), TAG, "config");
    ESP_RETURN_ON_ERROR(write_reg(REG_INIT_CTRL, 1), TAG, "init end");
    uint8_t status = 0;
    for (int i = 0; i < 15; i++) {
        vTaskDelay(pdMS_TO_TICKS(10) + 1);
        ESP_RETURN_ON_ERROR(read_regs(REG_STATUS, &status, 1), TAG, "status");
        if ((status & 0x0F) == STATUS_READY) {
            return ESP_OK;
        }
    }
    ESP_LOGE(TAG, "config not accepted, status %02x", status);
    return ESP_ERR_INVALID_RESPONSE;
}

esp_err_t tab5_imu_init(void)
{
    void *bus;
    ESP_RETURN_ON_ERROR(tab5_i2c_bus(&bus), TAG, "i2c");
    if (!imu) {
        const i2c_device_config_t cfg = {
            .dev_addr_length = I2C_ADDR_BIT_LEN_7,
            .device_address = 0x68,
            .scl_speed_hz = 400000,
        };
        ESP_RETURN_ON_ERROR(i2c_master_bus_add_device(bus, &cfg, &imu), TAG, "device");
    }
    uint8_t id;
    ESP_RETURN_ON_ERROR(read_regs(REG_CHIP_ID, &id, 1), TAG, "chip id");
    ESP_RETURN_ON_FALSE(id == CHIP_ID, ESP_ERR_NOT_FOUND, TAG, "chip id %02x", id);
    ESP_RETURN_ON_ERROR(write_reg(REG_CMD, CMD_SOFT_RESET), TAG, "reset");
    vTaskDelay(pdMS_TO_TICKS(10) + 1);
    ESP_RETURN_ON_ERROR(write_reg(REG_PWR_CONF, 0), TAG, "power save off");
    vTaskDelay(pdMS_TO_TICKS(1) + 1);
    ESP_RETURN_ON_ERROR(upload_config(), TAG, "configuration");
    ESP_RETURN_ON_ERROR(write_reg(REG_ACC_CONF, ACC_CONF_100HZ), TAG, "rate");
    ESP_RETURN_ON_ERROR(write_reg(REG_ACC_RANGE, ACC_RANGE_2G), TAG, "range");
    return write_reg(REG_PWR_CTRL, PWR_CTRL_ACC);
}

esp_err_t tab5_imu_accel(int16_t xyz[3])
{
    ESP_RETURN_ON_FALSE(imu, ESP_ERR_INVALID_STATE, TAG, "not initialized");
    uint8_t b[6];
    const esp_err_t err = read_regs(REG_ACC_DATA, b, sizeof(b));
    if (err == ESP_OK) {
        for (int i = 0; i < 3; i++) {
            xyz[i] = (int16_t)(b[2 * i] | b[2 * i + 1] << 8);
        }
    }
    return err;
}
