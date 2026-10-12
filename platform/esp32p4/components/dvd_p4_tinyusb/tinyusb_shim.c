#include "dvd_p4_tinyusb.h"

#include <stdatomic.h>

#include "esp_err.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/semphr.h"
#include "freertos/task.h"
#include "tinyusb.h"
#include "tinyusb_cdc_acm.h"
#include "tinyusb_default_config.h"
#include "tusb.h"

static atomic_uint_least32_t connection_generation;
static SemaphoreHandle_t receive_ready;
static SemaphoreHandle_t transmit_ready;

/* TinyUSB invokes this from its service task after an IN transfer. */
void tud_cdc_tx_complete_cb(uint8_t interface)
{
    if (interface == TINYUSB_CDC_ACM_0 && transmit_ready != NULL) {
        xSemaphoreGive(transmit_ready);
    }
}

static void received_data(int interface, cdcacm_event_t *event)
{
    (void)interface;
    (void)event;
    if (receive_ready != NULL) {
        xSemaphoreGive(receive_ready);
    }
}

static void line_state_changed(int interface, cdcacm_event_t *event)
{
    (void)interface;
    if (!event->line_state_changed_data.dtr) {
        if (transmit_ready != NULL) {
            xSemaphoreGive(transmit_ready);
        }
        atomic_fetch_add_explicit(&connection_generation, 1,
                                  memory_order_relaxed);
        if (receive_ready != NULL) {
            xSemaphoreGive(receive_ready);
        }
    }
}

int dvd_p4_tinyusb_install(void)
{
    const tinyusb_config_t usb_config = TINYUSB_DEFAULT_CONFIG();
    int result = tinyusb_driver_install(&usb_config);
    if (result != ESP_OK) {
        return result;
    }

    receive_ready = xSemaphoreCreateBinary();
    if (receive_ready == NULL) {
        return ESP_ERR_NO_MEM;
    }

    transmit_ready = xSemaphoreCreateBinary();
    if (transmit_ready == NULL) {
        vSemaphoreDelete(receive_ready);
        receive_ready = NULL;
        return ESP_ERR_NO_MEM;
    }

    const tinyusb_config_cdcacm_t cdc_config = {
        .cdc_port = TINYUSB_CDC_ACM_0,
        .callback_rx = received_data,
        .callback_rx_wanted_char = NULL,
        .callback_line_state_changed = line_state_changed,
        .callback_line_coding_changed = NULL,
    };
    return tinyusb_cdcacm_init(&cdc_config);
}

int dvd_p4_tinyusb_read(uint8_t *buffer, size_t capacity, size_t *received)
{
    return tinyusb_cdcacm_read(TINYUSB_CDC_ACM_0, buffer, capacity, received);
}

int dvd_p4_tinyusb_wait_readable(uint32_t timeout_ticks)
{
    if (tud_cdc_n_available(TINYUSB_CDC_ACM_0) != 0) {
        return ESP_OK;
    }
    if (receive_ready == NULL) {
        return ESP_ERR_INVALID_STATE;
    }
    return xSemaphoreTake(receive_ready, timeout_ticks) == pdTRUE
               ? ESP_OK : ESP_ERR_TIMEOUT;
}

size_t dvd_p4_tinyusb_write(const uint8_t *buffer, size_t length)
{
    return tinyusb_cdcacm_write_queue(TINYUSB_CDC_ACM_0, buffer, length);
}

int dvd_p4_tinyusb_flush(uint32_t timeout_ticks)
{
    return tinyusb_cdcacm_write_flush(TINYUSB_CDC_ACM_0, timeout_ticks);
}

void dvd_p4_tinyusb_kick(void)
{
    tud_cdc_n_write_flush(TINYUSB_CDC_ACM_0);
}

/* Wait for an IN completion instead of consuming CPU while the FIFO is full.
 * The FIFO check and binary semaphore retain a completion that arrives just
 * before the wait. A completion need not empty the whole FIFO. */
int dvd_p4_tinyusb_wait_writable(uint32_t timeout_us)
{
    if (transmit_ready == NULL) {
        return ESP_ERR_INVALID_STATE;
    }
    const int64_t deadline = esp_timer_get_time() + (int64_t)timeout_us;
    const int64_t tick_us = (int64_t)portTICK_PERIOD_MS * 1000;
    for (;;) {
        tud_cdc_n_write_flush(TINYUSB_CDC_ACM_0);
        if (tud_cdc_n_write_available(TINYUSB_CDC_ACM_0) != 0) {
            return ESP_OK;
        }
        const int64_t remaining = deadline - esp_timer_get_time();
        if (remaining <= 0) {
            return ESP_ERR_TIMEOUT;
        }
        const TickType_t ticks = (TickType_t)((remaining + tick_us - 1) / tick_us);
        xSemaphoreTake(transmit_ready, ticks);
    }
}

void dvd_p4_tinyusb_discard_output(void)
{
    tud_cdc_n_write_clear(TINYUSB_CDC_ACM_0);
}

bool dvd_p4_tinyusb_connected(void)
{
    return tud_cdc_n_connected(TINYUSB_CDC_ACM_0);
}

uint32_t dvd_p4_tinyusb_connection_generation(void)
{
    return atomic_load_explicit(&connection_generation, memory_order_relaxed);
}
