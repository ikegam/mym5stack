idf_component_register(
    SRCS "tab5_display.c" "tab5_keyboard.c" "tab5_rtc.c" "tab5_imu.c"
    INCLUDE_DIRS "include"
    PRIV_INCLUDE_DIRS "."
    PRIV_REQUIRES esp_lcd esp_driver_gpio esp_driver_i2c esp_driver_ledc esp_hw_support
)
