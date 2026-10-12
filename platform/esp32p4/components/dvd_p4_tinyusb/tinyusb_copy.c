#include <stdint.h>
#include <stdio.h>
#include <string.h>

#include "esp_heap_caps.h"

extern void dvd_p4_pie_copy_bytes(uint8_t *destination, const uint8_t *source,
                                  uint32_t length);

/* Non-overlapping RAM ranges, as required by memcpy. The PIE routine enables
 * mis_ld and mis_st and restores CFG. See Espressif's ESP32-P4 SIMD Instruction
 * Reference (accessed 2026-10-11), CFG and Data Alignment:
 * https://github.com/espressif/esp-dl/blob/master/tools/agents/skills/esp32p4-pie-simd/references/instructions.md
 */
void *dvd_p4_tinyusb_copy(void *destination, const void *source, size_t length)
{
    uint8_t *target = destination;
    const uint8_t *input = source;
    size_t remaining = length;
    /* Unaligned vector loads wrapped within a 16-byte word in the board
     * self-test. Align the source with a scalar prefix; stores are tested at
     * every byte alignment. Never read before or beyond the source range. */
    const size_t misalignment = (uintptr_t)input & 15;
    if (misalignment != 0 && remaining >= 128) {
        const size_t prefix = 16 - misalignment;
        memcpy(target, input, prefix);
        target += prefix;
        input += prefix;
        remaining -= prefix;
    }
    const size_t vector_length = remaining & ~(size_t)127;
    if (vector_length != 0) {
        dvd_p4_pie_copy_bytes(target, input, (uint32_t)vector_length);
        target += vector_length;
        input += vector_length;
        remaining -= vector_length;
    }
    if (remaining != 0) {
        memcpy(target, input, remaining);
    }
    return destination;
}

/* Hardware self-test: all byte alignments, vector/tail boundaries, guards,
 * and both directions between internal RAM and PSRAM. */
int dvd_p4_tinyusb_copy_self_test(void)
{
    static const size_t lengths[] = {0, 1, 15, 16, 17, 127, 128, 129,
                                    255, 256, 257, 360, 511, 512, 513, 720, 1024, 1537, 4096, 8192, 16380, 24576};
    const size_t capacity = 24704;
    for (unsigned placement = 0; placement < 4; ++placement) {
        const uint32_t source_caps = MALLOC_CAP_8BIT |
            ((placement & 1) ? MALLOC_CAP_SPIRAM : MALLOC_CAP_INTERNAL);
        const uint32_t target_caps = MALLOC_CAP_8BIT |
            ((placement & 2) ? MALLOC_CAP_SPIRAM : MALLOC_CAP_INTERNAL);
        uint8_t *source = heap_caps_aligned_alloc(16, capacity, source_caps);
        uint8_t *target = heap_caps_aligned_alloc(16, capacity, target_caps);
        if (source == NULL || target == NULL) {
            heap_caps_free(source);
            heap_caps_free(target);
            return -1;
        }
        for (size_t i = 0; i < capacity; ++i) {
            source[i] = (uint8_t)((i * 37 + 11) ^ (i >> 8) ^ (i >> 16));
        }
        for (size_t so = 0; so < 16; ++so) {
            for (size_t to = 0; to < 16; ++to) {
                for (size_t n = 0; n < sizeof(lengths) / sizeof(lengths[0]); ++n) {
                    const size_t length = lengths[n];
                    const size_t changed = 16 + so + length / 2;
                    if (length != 0) source[changed] ^= (uint8_t)(n + 1);
                    const size_t checked_length = length + 128;
                    memset(target, 0xa5, checked_length);
                    void *result = dvd_p4_tinyusb_copy(target + 16 + to,
                                                     source + 16 + so, length);
                    for (size_t i = 0; i < checked_length; ++i) {
                        const size_t source_index = i - to + so;
                        const uint8_t mutation = source_index == changed ? (uint8_t)(n + 1) : 0;
                        const uint8_t expected = i >= 16 + to && i < 16 + to + length
                            ? (uint8_t)(((source_index * 37 + 11) ^ (source_index >> 8) ^ (source_index >> 16)) ^ mutation) : 0xa5;
                        if (target[i] != expected || result != target + 16 + to) {
                            printf("FIFO copy mismatch placement=%u so=%u to=%u len=%u index=%u actual=%u expected=%u\n",
                                   placement, (unsigned)so, (unsigned)to, (unsigned)length,
                                   (unsigned)i, target[i], expected);
                            heap_caps_free(source);
                            heap_caps_free(target);
                            return -2;
                        }
                    }
                    if (length != 0) source[changed] ^= (uint8_t)(n + 1);
                }
            }
        }
        heap_caps_free(source);
        heap_caps_free(target);
    }
    return 0;
}
