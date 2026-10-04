#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

int dvd_p4_tinyusb_install(void);
int dvd_p4_tinyusb_read(uint8_t *buffer, size_t capacity, size_t *received);
int dvd_p4_tinyusb_wait_readable(uint32_t timeout_ticks);
size_t dvd_p4_tinyusb_write(const uint8_t *buffer, size_t length);
int dvd_p4_tinyusb_flush(uint32_t timeout_ticks);
void dvd_p4_tinyusb_kick(void);
int dvd_p4_tinyusb_wait_writable(uint32_t timeout_us);
void dvd_p4_tinyusb_discard_output(void);
bool dvd_p4_tinyusb_connected(void);
uint32_t dvd_p4_tinyusb_connection_generation(void);

#ifdef __cplusplus
}
#endif
