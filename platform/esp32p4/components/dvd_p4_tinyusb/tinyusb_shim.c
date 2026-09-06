#include "dvd_p4_tinyusb.h"

#include "tinyusb.h"
#include "tinyusb_cdc_acm.h"
#include "tinyusb_default_config.h"
#include "tusb.h"

int dvd_p4_tinyusb_install(void)
{
    const tinyusb_config_t usb_config = TINYUSB_DEFAULT_CONFIG();
    int result = tinyusb_driver_install(&usb_config);
    if (result != ESP_OK) {
        return result;
    }

    const tinyusb_config_cdcacm_t cdc_config = {
        .cdc_port = TINYUSB_CDC_ACM_0,
        .callback_rx = NULL,
        .callback_rx_wanted_char = NULL,
        .callback_line_state_changed = NULL,
        .callback_line_coding_changed = NULL,
    };
    return tinyusb_cdcacm_init(&cdc_config);
}

int dvd_p4_tinyusb_read(uint8_t *buffer, size_t capacity, size_t *received)
{
    return tinyusb_cdcacm_read(TINYUSB_CDC_ACM_0, buffer, capacity, received);
}

size_t dvd_p4_tinyusb_write(const uint8_t *buffer, size_t length)
{
    return tinyusb_cdcacm_write_queue(TINYUSB_CDC_ACM_0, buffer, length);
}

int dvd_p4_tinyusb_flush(uint32_t timeout_ticks)
{
    return tinyusb_cdcacm_write_flush(TINYUSB_CDC_ACM_0, timeout_ticks);
}

bool dvd_p4_tinyusb_connected(void)
{
    return tud_cdc_n_connected(TINYUSB_CDC_ACM_0);
}
