/*
 * Exact ESP32-P4 PIE half-sample prediction for 8- or 16-pixel rows.
 *
 * The caller supplies bounds-checked frame-picture block plans. Each
 * interpolation phase follows H.262 (02/2000) clauses 7.6.4 and 7.6.8.
 * Rounded two-sample averages use
 *
 *     ceil((a + b) / 2) = (a | b) - ((a ^ b) >> 1)
 *
 * in sixteen unsigned byte lanes. Diagonal prediction composes rounded
 * horizontal pairs and subtracts the one possible over-rounding case.
 *
 * Assemble with -march=rv32imafc_xespv.
 */

    /* Keep the repeatedly entered pixel kernels in internal instruction RAM. */
    .section .iram1,"ax",@progbits
    .balign 4

    .macro set_q_u8 qreg, value
    li t4, (\value * 0x01010101)
    esp.movi.32.q \qreg, t4, 0
    esp.movi.32.q \qreg, t4, 1
    esp.movi.32.q \qreg, t4, 2
    esp.movi.32.q \qreg, t4, 3
    .endm

    .macro load_pixels_fixed qreg, pointer, width
    .if \width == 16
    esp.vld.128.ip \qreg, \pointer, 0
    .else
    esp.vld.l.64.ip \qreg, \pointer, 0
    .endif
    .endm

    .macro store_pixels_fixed qreg, pointer, width
    .if \width == 16
    esp.vst.128.ip \qreg, \pointer, 0
    .else
    esp.vst.l.64.ip \qreg, \pointer, 0
    .endif
    .endm

    .macro rounded_average output, left, right
    esp.xorq q3, \left, \right
    esp.andq q2, q3, q5
    esp.orq \output, \left, \right
    esp.vsrd.8 q3, q3, q6
    /* Correct the arithmetic byte shift into an unsigned logical shift. */
    esp.xorq q3, q3, q2
    esp.vsub.u8 \output, \output, q3
    .endm

    /* Exact ceil((left + right) / 2) using widened unsigned QACC lanes.
     * Adding one explicitly avoids relying on unsigned SRCMB rounding. */
    .macro rounded_average_qacc output, left, right
    esp.mov.u8.qacc \left
    esp.vmulas.u8.qacc \right, q6
    esp.vmulas.u8.qacc q6, q6
    esp.srcmb.u8.qacc \output, s1, 0
    .endm

    /* Computes ceil((left + right) / 2) and the pair's low-bit parity. */
    .macro horizontal_pair output, parity, left, right
    esp.xorq q3, \left, \right
    rounded_average_qacc \output, \left, \right
    esp.andq \parity, q3, q6
    .endm

    /* Combines adjacent horizontal pairs into the exact diagonal result. */
    .macro diagonal_pairs output, top, bottom, top_parity, bottom_parity
    esp.orq \top_parity, \top_parity, \bottom_parity
    esp.xorq q3, \top, \bottom
    esp.andq q3, q3, q6
    esp.andq \top_parity, \top_parity, q3
    rounded_average_qacc \output, \top, \bottom
    esp.vsub.u8 \output, \output, \top_parity
    .endm

    /* Leaves one interpolated row in q4. */
    .macro interpolate_fixed source, stride, phase, width
    beqz \phase, .Linteger_\@
    li t4, 1
    beq \phase, t4, .Lhorizontal_\@
    li t4, 2
    beq \phase, t4, .Lvertical_\@

    /*
     * Exact diagonal interpolation from three rounded two-tap averages.
     * If p0 and p1 record whether each horizontal source pair has odd sum,
     *
     *   ceil((a+b+c+d)/4)
     *     = ceil((ceil((a+b)/2) + ceil((c+d)/2))/2)
     *       - ((p0 | p1) & ((h0 ^ h1) & 1)).
     *
     * This needs each source vector once instead of the previous high/low
     * decomposition's two loads per tap, for both eight- and sixteen-byte
     * rows. q5 remains the byte sign mask and q6 the byte value one.
     */
    load_pixels_fixed q0, \source, \width
    addi t3, \source, 1
    load_pixels_fixed q1, t3, \width

    /* h0 = ceil((a+b)/2), with p0 retained in q7. */
    esp.xorq q3, q0, q1
    esp.andq q7, q3, q6
    esp.andq q2, q3, q5
    esp.orq q4, q0, q1
    esp.vsrd.8 q3, q3, q6
    esp.xorq q3, q3, q2
    esp.vsub.u8 q4, q4, q3

    add t3, \source, \stride
    load_pixels_fixed q0, t3, \width
    addi t3, t3, 1
    load_pixels_fixed q1, t3, \width

    /* h1 = ceil((c+d)/2), adding p1 to the correction predicate. */
    esp.xorq q3, q0, q1
    esp.andq q2, q3, q6
    esp.orq q7, q7, q2
    esp.andq q2, q3, q5
    esp.orq q0, q0, q1
    esp.vsrd.8 q3, q3, q6
    esp.xorq q3, q3, q2
    esp.vsub.u8 q0, q0, q3

    /* Correct the one case where composing rounded averages over-rounds. */
    esp.xorq q3, q4, q0
    esp.andq q3, q3, q6
    esp.andq q7, q7, q3
    rounded_average q4, q4, q0
    esp.vsub.u8 q4, q4, q7
    j .Linterpolate_done_\@

.Lhorizontal_\@:
    load_pixels_fixed q0, \source, \width
    addi t3, \source, 1
    load_pixels_fixed q1, t3, \width
    rounded_average_qacc q4, q0, q1
    j .Linterpolate_done_\@

.Lvertical_\@:
    load_pixels_fixed q0, \source, \width
    add t3, \source, \stride
    load_pixels_fixed q1, t3, \width
    rounded_average_qacc q4, q0, q1
    j .Linterpolate_done_\@

.Linteger_\@:
    load_pixels_fixed q4, \source, \width
.Linterpolate_done_\@:
    .endm

    /* One interpolation phase selected once outside the pixel-row loop. */
    .macro interpolate_phase_fixed source, stride, phase, width
    .if \phase == 0
    load_pixels_fixed q4, \source, \width
    .elseif \phase == 1
    load_pixels_fixed q0, \source, \width
    addi t3, \source, 1
    load_pixels_fixed q1, t3, \width
    rounded_average_qacc q4, q0, q1
    .elseif \phase == 2
    load_pixels_fixed q0, \source, \width
    add t3, \source, \stride
    load_pixels_fixed q1, t3, \width
    rounded_average_qacc q4, q0, q1
    .else
    .error "diagonal rows use the cross-row reuse path"
    .endif
    .endm

    .macro forward_rows_fixed width, phase
.Lforward_rows_\@:
    interpolate_phase_fixed a1, a4, \phase, \width
    store_pixels_fixed q4, a0, \width
    add a0, a0, a3
    add a1, a1, a4
    addi t6, t6, -1
    bnez t6, .Lforward_rows_\@
    j .Lblock_done
    .endm

    /* One compile-time-selected interpolation used by bidirectional rows. */
    .macro interpolate_bidir_fixed source, stride, phase, width
    .if \phase == 0
    load_pixels_fixed q4, \source, \width
    .elseif \phase == 1
    li s1, 1
    load_pixels_fixed q0, \source, \width
    addi t3, \source, 1
    load_pixels_fixed q1, t3, \width
    rounded_average_qacc q4, q0, q1
    .elseif \phase == 2
    li s1, 1
    load_pixels_fixed q0, \source, \width
    add t3, \source, \stride
    load_pixels_fixed q1, t3, \width
    rounded_average_qacc q4, q0, q1
    .else
    li s1, 2
    load_pixels_fixed q0, \source, \width
    addi t3, \source, 1
    load_pixels_fixed q1, t3, \width
    add t3, \source, \stride
    load_pixels_fixed q2, t3, \width
    addi t3, t3, 1
    load_pixels_fixed q3, t3, \width
    esp.mov.u8.qacc q0
    esp.vmulas.u8.qacc q1, q6
    esp.vmulas.u8.qacc q2, q6
    esp.vmulas.u8.qacc q3, q6
    esp.vmulas.u8.qacc q6, q6
    esp.vmulas.u8.qacc q6, q6
    esp.srcmb.u8.qacc q4, s1, 0
    .endif
    .endm

    .macro bidirectional_rows_fixed width, forward_phase, backward_phase
.Lbidirectional_rows_\@:
    interpolate_bidir_fixed a1, a4, \forward_phase, \width
    esp.orq q7, q4, q4
    interpolate_bidir_fixed a2, a5, \backward_phase, \width
    li s1, 1
    rounded_average_qacc q4, q7, q4
    store_pixels_fixed q4, a0, \width

    add a0, a0, a3
    add a1, a1, a4
    add a2, a2, a5
    addi t6, t6, -1
    bnez t6, .Lbidirectional_rows_\@
    j .Lblock_done
    .endm

    /* Process every row after specializing the block width at assembly time. */
    .macro process_block_fixed width
    bnez s10, .Lbidirectional_dispatch_\@
    beqz s8, .Lforward_integer_\@
    li t4, 1
    beq s8, t4, .Lforward_horizontal_\@
    li t4, 2
    beq s8, t4, .Lforward_vertical_\@
    j .Lforward_diagonal_\@

.Lforward_integer_\@:
    forward_rows_fixed \width, 0
.Lforward_horizontal_\@:
    forward_rows_fixed \width, 1
.Lforward_vertical_\@:
    forward_rows_fixed \width, 2

.Lbidirectional_dispatch_\@:
    slli t4, s8, 2
    or t4, t4, s9
    beqz t4, .Lbidir_0_0_\@
    li t5, 1
    beq t4, t5, .Lbidir_0_1_\@
    li t5, 2
    beq t4, t5, .Lbidir_0_2_\@
    li t5, 3
    beq t4, t5, .Lbidir_0_3_\@
    li t5, 4
    beq t4, t5, .Lbidir_1_0_\@
    li t5, 5
    beq t4, t5, .Lbidir_1_1_\@
    li t5, 6
    beq t4, t5, .Lbidir_1_2_\@
    li t5, 7
    beq t4, t5, .Lbidir_1_3_\@
    li t5, 8
    beq t4, t5, .Lbidir_2_0_\@
    li t5, 9
    beq t4, t5, .Lbidir_2_1_\@
    li t5, 10
    beq t4, t5, .Lbidir_2_2_\@
    li t5, 11
    beq t4, t5, .Lbidir_2_3_\@
    li t5, 12
    beq t4, t5, .Lbidir_3_0_\@
    li t5, 13
    beq t4, t5, .Lbidir_3_1_\@
    li t5, 14
    beq t4, t5, .Lbidir_3_2_\@
    bidirectional_rows_fixed \width, 3, 3
.Lbidir_0_0_\@:
    bidirectional_rows_fixed \width, 0, 0
.Lbidir_0_1_\@:
    bidirectional_rows_fixed \width, 0, 1
.Lbidir_0_2_\@:
    bidirectional_rows_fixed \width, 0, 2
.Lbidir_0_3_\@:
    bidirectional_rows_fixed \width, 0, 3
.Lbidir_1_0_\@:
    bidirectional_rows_fixed \width, 1, 0
.Lbidir_1_1_\@:
    bidirectional_rows_fixed \width, 1, 1
.Lbidir_1_2_\@:
    bidirectional_rows_fixed \width, 1, 2
.Lbidir_1_3_\@:
    bidirectional_rows_fixed \width, 1, 3
.Lbidir_2_0_\@:
    bidirectional_rows_fixed \width, 2, 0
.Lbidir_2_1_\@:
    bidirectional_rows_fixed \width, 2, 1
.Lbidir_2_2_\@:
    bidirectional_rows_fixed \width, 2, 2
.Lbidir_2_3_\@:
    bidirectional_rows_fixed \width, 2, 3
.Lbidir_3_0_\@:
    bidirectional_rows_fixed \width, 3, 0
.Lbidir_3_1_\@:
    bidirectional_rows_fixed \width, 3, 1
.Lbidir_3_2_\@:
    bidirectional_rows_fixed \width, 3, 2

.Lforward_diagonal_\@:
    li s1, 2
    /* Retain each bottom source row as the next iteration's top row. */
    load_pixels_fixed q0, a1, \width
    addi t3, a1, 1
    load_pixels_fixed q1, t3, \width
.Lforward_diagonal_rows_\@:
    add t3, a1, a4
    load_pixels_fixed q2, t3, \width
    addi t3, t3, 1
    load_pixels_fixed q3, t3, \width
    esp.mov.u8.qacc q0
    esp.vmulas.u8.qacc q1, q6
    esp.vmulas.u8.qacc q2, q6
    esp.vmulas.u8.qacc q3, q6
    esp.vmulas.u8.qacc q6, q6
    esp.vmulas.u8.qacc q6, q6
    esp.srcmb.u8.qacc q4, s1, 0
    store_pixels_fixed q4, a0, \width
    esp.orq q0, q2, q2
    esp.orq q1, q3, q3
    add a0, a0, a3
    add a1, a1, a4
    addi t6, t6, -1
    bnez t6, .Lforward_diagonal_rows_\@
    li s1, 1
    j .Lblock_done
    .endm

    /*
     * void dvd_p4_pie_motion_block(const PieMotionBlock *block);
     *
     * Layout (all fields are 32-bit on RV32):
     *   0 dst, 4 forward, 8 backward,
     *   12 dst_stride, 16 forward_stride, 20 backward_stride,
     *   24 width, 28 height, 32 forward_phase, 36 backward_phase,
     *   40 average.
     */
    .global dvd_p4_pie_motion_block
    .type dvd_p4_pie_motion_block, @function
dvd_p4_pie_motion_block:
    li a1, 1
    j dvd_p4_pie_motion_blocks
    .size dvd_p4_pie_motion_block, .-dvd_p4_pie_motion_block

    /* Amortizes register and PIE configuration setup across adjacent blocks. */
    .global dvd_p4_pie_motion_blocks
    .type dvd_p4_pie_motion_blocks, @function
dvd_p4_pie_motion_blocks:
    addi sp, sp, -48
    sw s0, 0(sp)
    sw s1, 4(sp)
    sw s8, 8(sp)
    sw s9, 12(sp)
    sw s10, 16(sp)
    sw s11, 20(sp)

    sw a0, 32(sp)
    sw a1, 36(sp)

    /* Permit the checked but generally unaligned frame addresses. */
    esp.movx.r.cfg s11
    esp.movx.r.sar t5
    sw t5, 24(sp)
    /* DOWN plus an explicit +1 computes ceil(sum / 2) for unsigned lanes. */
    andi t4, s11, -241
    ori t4, t4, 3
    esp.movx.w.cfg t4
    li s1, 1
    esp.movx.w.sar s1
    set_q_u8 q5, 128
    set_q_u8 q6, 1

.Lblock:
    lw t3, 32(sp)
    lw a0, 0(t3)
    lw a1, 4(t3)
    lw a2, 8(t3)
    lw a3, 12(t3)
    lw a4, 16(t3)
    lw a5, 20(t3)
    lw s0, 24(t3)
    lw t6, 28(t3)
    lw s8, 32(t3)
    lw s9, 36(t3)
    lw s10, 40(t3)

    li t4, 16
    beq s0, t4, .Lwidth_16
    process_block_fixed 8
.Lwidth_16:
    process_block_fixed 16

.Lblock_done:
    lw t3, 32(sp)
    addi t3, t3, 44
    sw t3, 32(sp)
    lw t4, 36(sp)
    addi t4, t4, -1
    sw t4, 36(sp)
    bnez t4, .Lblock

    esp.movx.w.cfg s11
    lw s1, 24(sp)
    esp.movx.w.sar s1
    lw s0, 0(sp)
    lw s1, 4(sp)
    lw s8, 8(sp)
    lw s9, 12(sp)
    lw s10, 16(sp)
    lw s11, 20(sp)
    addi sp, sp, 48
    ret
    .size dvd_p4_pie_motion_blocks, .-dvd_p4_pie_motion_blocks

    /*
     * void dvd_p4_pie_add_residual_block(
     *     uint8_t *destination, uint32_t stride, const int16_t *residual);
     *
     * H.262 7.6.8 adds each signed spatial residual to an unsigned prediction
     * and saturates the result to [0, 255]. VLDEXT widens the eight destination
     * bytes, VSAT performs the asymmetric clamp, and VUNZIP packs the low byte
     * of each resulting halfword for the 64-bit row store.
     */
    .global dvd_p4_pie_add_residual_block
    .type dvd_p4_pie_add_residual_block, @function
dvd_p4_pie_add_residual_block:
    esp.movx.r.cfg t3
    ori t4, t3, 3
    esp.movx.w.cfg t4
    li a4, 255
    li a5, 0
    esp.zero.q q3

    .macro add_residual_row advance=1
    esp.vld.l.64.ip q2, a0, 0
    esp.vext.u8 q0, q1, q2
    esp.vld.128.ip q1, a2, 16
    esp.vadd.s16 q2, q0, q1
    esp.vsat.s16 q2, q2, a4, a5
    esp.vunzip.8 q2, q3
    esp.vst.l.64.ip q2, a0, 0
    .if \advance
    add a0, a0, a1
    .endif
    .endm

    add_residual_row
    add_residual_row
    add_residual_row
    add_residual_row
    add_residual_row
    add_residual_row
    add_residual_row
    add_residual_row 0
    esp.movx.w.cfg t3
    ret
    .size dvd_p4_pie_add_residual_block, .-dvd_p4_pie_add_residual_block

    /* Copy a non-overlapping byte range whose length is a multiple of 128.
       PIE load/store form: Espressif, "Explore the PIE capabilities on the
       ESP32-P4" (2024-12), "Memory Copy Acceleration".
       https://developer.espressif.com/blog/2024/12/pie-introduction/ */
    .global dvd_p4_pie_copy_bytes
    .type dvd_p4_pie_copy_bytes, @function
dvd_p4_pie_copy_bytes:
    beqz a2, .Lcopy_done
    addi sp, sp, -16
    sw s11, 0(sp)
    esp.movx.r.cfg s11
    /* Use the motion kernel's PIE mode for the aligned vector transfers. */
    andi t4, s11, -241
    ori t4, t4, 3
    esp.movx.w.cfg t4
.Lcopy_loop:
    esp.vld.128.ip q0, a1, 16
    esp.vld.128.ip q1, a1, 16
    esp.vld.128.ip q2, a1, 16
    esp.vld.128.ip q3, a1, 16
    esp.vld.128.ip q4, a1, 16
    esp.vld.128.ip q5, a1, 16
    esp.vld.128.ip q6, a1, 16
    esp.vld.128.ip q7, a1, 16
    esp.vst.128.ip q0, a0, 16
    esp.vst.128.ip q1, a0, 16
    esp.vst.128.ip q2, a0, 16
    esp.vst.128.ip q3, a0, 16
    esp.vst.128.ip q4, a0, 16
    esp.vst.128.ip q5, a0, 16
    esp.vst.128.ip q6, a0, 16
    esp.vst.128.ip q7, a0, 16
    addi a2, a2, -128
    bnez a2, .Lcopy_loop
    esp.movx.w.cfg s11
    lw s11, 0(sp)
    addi sp, sp, 16
.Lcopy_done:
    ret
    .size dvd_p4_pie_copy_bytes, .-dvd_p4_pie_copy_bytes
