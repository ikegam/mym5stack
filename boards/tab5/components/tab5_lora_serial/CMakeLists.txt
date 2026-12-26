idf_component_register(
    SRCS "tab5_lora_serial.c"
    INCLUDE_DIRS "include"
    PRIV_REQUIRES tab5_display usb
)

# See __wrap_usb_host_transfer_submit in the source.
target_link_libraries(${COMPONENT_LIB} INTERFACE "-Wl,--wrap=usb_host_transfer_submit")
