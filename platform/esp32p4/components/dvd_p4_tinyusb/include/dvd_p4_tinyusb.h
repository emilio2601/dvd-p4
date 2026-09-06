#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

int dvd_p4_tinyusb_install(void);
int dvd_p4_tinyusb_read(uint8_t *buffer, size_t capacity, size_t *received);
size_t dvd_p4_tinyusb_write(const uint8_t *buffer, size_t length);
int dvd_p4_tinyusb_flush(uint32_t timeout_ticks);
bool dvd_p4_tinyusb_connected(void);

#ifdef __cplusplus
}
#endif
