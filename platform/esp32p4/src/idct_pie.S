/*
 * Signed 16-bit Q15 kernels for the ESP32-P4 PIE unit.
 *
 * Rust owns the transform structure and tables. Assemble with
 * -march=rv32imafc_xespv.
 */

    /* Keep the repeatedly entered transform kernels in internal instruction RAM. */
    .section .iram1,"ax",@progbits
    .balign 4

    /* One row of the register-resident Q15 horizontal pass. */
    .macro q15_horizontal_row
    esp.vld.128.ip q7, a0, 16
    esp.zero.qacc
    esp.vsmulas.s16.qacc q0, q7, 0
    esp.vsmulas.s16.qacc q1, q7, 1
    esp.vsmulas.s16.qacc q2, q7, 2
    esp.vsmulas.s16.qacc q3, q7, 3
    esp.vsmulas.s16.qacc q4, q7, 4
    esp.vsmulas.s16.qacc q5, q7, 5
    mv a5, a1
    esp.vld.128.ip q6, a5, 16
    esp.vsmulas.s16.qacc q6, q7, 6
    esp.vld.128.ip q6, a5, 16
    esp.vsmulas.s16.qacc q6, q7, 7
    esp.srcmb.s16.qacc q6, t5, 1
    esp.vst.128.ip q6, a3, 16
    .endm

    /* One row of the register-resident Q15 vertical pass. */
    .macro q15_vertical_row
    esp.vld.128.ip q7, a2, 16
    esp.zero.qacc
    esp.vsmulas.s16.qacc q0, q7, 0
    esp.vsmulas.s16.qacc q1, q7, 1
    esp.vsmulas.s16.qacc q2, q7, 2
    esp.vsmulas.s16.qacc q3, q7, 3
    esp.vsmulas.s16.qacc q4, q7, 4
    esp.vsmulas.s16.qacc q5, q7, 5
    mv a5, a3
    esp.vld.128.ip q6, a5, 16
    esp.vsmulas.s16.qacc q6, q7, 6
    esp.vld.128.ip q6, a5, 16
    esp.vsmulas.s16.qacc q6, q7, 7
    esp.srcmb.s16.qacc q6, t5, 1
    esp.vclamp.s16 q6, q6, 8
    esp.vst.128.ip q6, a4, 16
    .endm

    /*
     * void dvd_p4_pie_q15_transform(
     *     const int16_t coefficients[8][8],
     *     const int16_t basis_by_frequency[8][8],
     *     const int16_t basis_by_output[8][8],
     *     int16_t horizontal[8][8],
     *     int16_t output[8][8]);
     *
     * The first pass narrows Q15 accumulators by 14 bits to a Q1 signed-16
     * intermediate. The second pass narrows Q16 accumulators by 18 bits,
     * including the IDCT's factor of four, then clamps to [-256, 255].
     */
    .global dvd_p4_pie_q15_transform
    .type dvd_p4_pie_q15_transform, @function
dvd_p4_pie_q15_transform:
    /* This is a leaf routine, so preserve PIE state in caller-saved scalar
     * registers rather than spilling callee-saved registers to the stack. */
    esp.movx.r.cfg t3
    esp.movx.r.sar t4

    /* Select HALF_UP: nearest integer, with ties away from zero. */
    andi a5, t3, -241
    ori a5, a5, 64
    esp.movx.w.cfg a5

    /* The shift is held in SAR and repeated in the toolchain's AR operand. */
    li t5, 14
    esp.movx.w.sar t5

    /* Pin six of eight basis vectors across all coefficient rows. q6 is the
     * scratch basis/output register and q7 holds the current coefficients. */
    esp.vld.128.ip q0, a1, 16
    esp.vld.128.ip q1, a1, 16
    esp.vld.128.ip q2, a1, 16
    esp.vld.128.ip q3, a1, 16
    esp.vld.128.ip q4, a1, 16
    esp.vld.128.ip q5, a1, 16
    q15_horizontal_row
    q15_horizontal_row
    q15_horizontal_row
    q15_horizontal_row
    q15_horizontal_row
    q15_horizontal_row
    q15_horizontal_row
    q15_horizontal_row

    /* Rewind the post-incremented horizontal scratch pointer. */
    addi a3, a3, -128
    li t5, 18
    esp.movx.w.sar t5

    /* Pin six horizontal rows across all output rows. The basis row moves
     * through q7; q6 remains available for rows six/seven and the result. */
    esp.vld.128.ip q0, a3, 16
    esp.vld.128.ip q1, a3, 16
    esp.vld.128.ip q2, a3, 16
    esp.vld.128.ip q3, a3, 16
    esp.vld.128.ip q4, a3, 16
    esp.vld.128.ip q5, a3, 16
    q15_vertical_row
    q15_vertical_row
    q15_vertical_row
    q15_vertical_row
    q15_vertical_row
    q15_vertical_row
    q15_vertical_row
    q15_vertical_row

    esp.movx.w.sar t4
    esp.movx.w.cfg t3
    ret
    .size dvd_p4_pie_q15_transform, .-dvd_p4_pie_q15_transform

    /*
     * void dvd_p4_pie_q15_dc_mismatch_transform(
     *     const int16_t horizontal_dc[8],
     *     const int16_t horizontal_mismatch[8],
     *     const int16_t vertical_dc[8],
     *     const int16_t vertical_mismatch_by_output[8][8],
     *     int16_t output[8][8]);
     *
     * The caller has already performed Q15 horizontal rounding for the only
     * two possible source coefficients. Each loop iteration generates one
     * complete spatial row with two lane-wise multiplies instead of a dense
     * eight-term dot product.
     */
    .global dvd_p4_pie_q15_dc_mismatch_transform
    .type dvd_p4_pie_q15_dc_mismatch_transform, @function
dvd_p4_pie_q15_dc_mismatch_transform:
    esp.movx.r.cfg t3
    esp.movx.r.sar t4

    andi a5, t3, -241
    ori a5, a5, 64
    esp.movx.w.cfg a5
    li t5, 18
    esp.movx.w.sar t5

    esp.vld.128.ip q0, a0, 0
    esp.vld.128.ip q1, a1, 0
    esp.vld.128.ip q2, a2, 0
    li t0, 8
.Lq15_dc_mismatch_row:
    esp.vld.128.ip q3, a3, 16
    esp.zero.qacc
    esp.vmulas.s16.qacc q0, q2
    esp.vmulas.s16.qacc q1, q3
    esp.srcmb.s16.qacc q3, t5, 1
    esp.vclamp.s16 q3, q3, 8
    esp.vst.128.ip q3, a4, 16
    addi t0, t0, -1
    bnez t0, .Lq15_dc_mismatch_row

    esp.movx.w.sar t4
    esp.movx.w.cfg t3
    ret
    .size dvd_p4_pie_q15_dc_mismatch_transform, .-dvd_p4_pie_q15_dc_mismatch_transform

    /*
     * void dvd_p4_pie_inverse_quantize_intra(
     *     const int16_t coefficients[64],
     *     const int16_t scaled_weights[64],
     *     int16_t output[64],
     *     int32_t reconstructed_dc,
     *     const int16_t ones[8]);
     *
     * Each AC result is coefficient * (weight * quantizer_scale) / 16,
     * truncated toward zero and saturated to [-2048, 2047]. The special DC
     * lane is replaced from reconstructed_dc, then XACC sums all lanes and
     * toggles the final coefficient when MPEG mismatch parity is even.
     */
    .global dvd_p4_pie_inverse_quantize_intra
    .type dvd_p4_pie_inverse_quantize_intra, @function
dvd_p4_pie_inverse_quantize_intra:
    /* Preserve the output base and special DC value across the PIE loop. */
    mv t3, a2
    mv t4, a3

    esp.movx.r.cfg t5
    esp.movx.r.sar t6

    /* DOWN is truncation toward zero, matching signed Rust division. */
    andi a5, t5, -241
    /* DOWN plus hardware handling for the possibly unaligned syntax input. */
    ori a5, a5, 50
    esp.movx.w.cfg a5
    li a5, 4
    esp.movx.w.sar a5

    li t0, 8
.Lquantize_intra:
    esp.vld.128.ip q0, a0, 16
    esp.vld.128.ip q1, a1, 16
    esp.zero.qacc
    esp.vmulas.s16.qacc q0, q1
    esp.srcmb.s16.qacc q2, a5, 1
    esp.vclamp.s16 q2, q2, 11
    esp.vst.128.ip q2, a2, 16
    addi t0, t0, -1
    bnez t0, .Lquantize_intra

    /* DC is not matrix-weighted. Include the replacement in mismatch sum. */
    sh t4, 0(t3)

    /* XACC computes sum(output[i] * 1) eight lanes at a time. */
    esp.vld.128.ip q3, a4, 0
    mv a3, t3
    esp.zero.xacc
    li t0, 8
.Lquantize_sum:
    esp.vld.128.ip q0, a3, 16
    esp.vmulas.s16.xacc q0, q3
    addi t0, t0, -1
    bnez t0, .Lquantize_sum
    esp.movx.r.xacc.l a4
    andi a4, a4, 1
    bnez a4, .Lquantize_done

    /* Mismatch control toggles bit zero of the final coefficient. */
    lh a5, 126(t3)
    xori a5, a5, 1
    sh a5, 126(t3)

.Lquantize_done:

    esp.movx.w.sar t6
    esp.movx.w.cfg t5
    ret
    .size dvd_p4_pie_inverse_quantize_intra, .-dvd_p4_pie_inverse_quantize_intra

    /*
     * void dvd_p4_pie_inverse_quantize_non_intra(
     *     const int16_t coefficients[64],
     *     const int16_t scaled_weights[64],
     *     int16_t output[64],
     *     const int16_t ones[8]);
     *
     * Eight signed-16-bit lanes form 2 * coefficient + sign(coefficient),
     * multiply by weight * quantizer_scale, divide by 32 toward zero, and
     * saturate to [-2048, 2047]. XACC then applies MPEG mismatch parity.
     */
    .global dvd_p4_pie_inverse_quantize_non_intra
    .type dvd_p4_pie_inverse_quantize_non_intra, @function
dvd_p4_pie_inverse_quantize_non_intra:
    mv t3, a2

    esp.movx.r.cfg t4
    esp.movx.r.sar t5

    /* DOWN matches signed Rust division; bit one permits unaligned loads. */
    andi a4, t4, -241
    ori a4, a4, 50
    esp.movx.w.cfg a4
    li t6, 5
    esp.movx.w.sar t6

    esp.zero.q q5
    li t0, 8
.Lquantize_non_intra:
    esp.vld.128.ip q0, a0, 16
    esp.vld.128.ip q1, a1, 16
    /* LT gives -1 for negative lanes; GT gives -1 for positive lanes. */
    esp.vcmp.lt.s16 q2, q0, q5
    esp.vcmp.gt.s16 q3, q0, q5
    esp.vsub.s16 q2, q2, q3
    esp.vadd.s16 q0, q0, q0
    esp.vadd.s16 q0, q0, q2
    esp.zero.qacc
    esp.vmulas.s16.qacc q0, q1
    esp.srcmb.s16.qacc q2, t6, 1
    esp.vclamp.s16 q2, q2, 11
    esp.vst.128.ip q2, a2, 16
    addi t0, t0, -1
    bnez t0, .Lquantize_non_intra

    esp.vld.128.ip q4, a3, 0
    mv a3, t3
    esp.zero.xacc
    li t0, 8
.Lquantize_non_intra_sum:
    esp.vld.128.ip q0, a3, 16
    esp.vmulas.s16.xacc q0, q4
    addi t0, t0, -1
    bnez t0, .Lquantize_non_intra_sum
    esp.movx.r.xacc.l a4
    andi a4, a4, 1
    bnez a4, .Lquantize_non_intra_done

    lh a5, 126(t3)
    xori a5, a5, 1
    sh a5, 126(t3)

.Lquantize_non_intra_done:
    esp.movx.w.sar t5
    esp.movx.w.cfg t4
    ret
    .size dvd_p4_pie_inverse_quantize_non_intra, .-dvd_p4_pie_inverse_quantize_non_intra

    /*
     * void dvd_p4_pie_write_intra_block(
     *     uint8_t *destination, uint32_t stride, const int16_t samples[64]);
     *
     * Saturate signed spatial samples to [0, 255], pack each eight-sample row,
     * and write it once to the caller-validated frame destination.
     */
    .global dvd_p4_pie_write_intra_block
    .type dvd_p4_pie_write_intra_block, @function
dvd_p4_pie_write_intra_block:
    esp.movx.r.cfg t3
    ori t4, t3, 3
    esp.movx.w.cfg t4
    li a4, 255
    li a5, 0
    esp.zero.q q3

    .macro write_intra_row advance=1
    esp.vld.128.ip q1, a2, 16
    esp.vsat.s16 q2, q1, a4, a5
    esp.vunzip.8 q2, q3
    esp.vst.l.64.ip q2, a0, 0
    .if \advance
    add a0, a0, a1
    .endif
    .endm

    write_intra_row
    write_intra_row
    write_intra_row
    write_intra_row
    write_intra_row
    write_intra_row
    write_intra_row
    write_intra_row 0
    esp.movx.w.cfg t3
    ret
    .size dvd_p4_pie_write_intra_block, .-dvd_p4_pie_write_intra_block

    /*
     * void dvd_p4_pie_write_intra_blocks(
     *     const PieIntraBlock *blocks, uint32_t count);
     *
     * PieIntraBlock is three RV32 words: destination, stride, samples.
     */
    .global dvd_p4_pie_write_intra_blocks
    .type dvd_p4_pie_write_intra_blocks, @function
dvd_p4_pie_write_intra_blocks:
    mv t0, a0
    mv t1, a1
    esp.movx.r.cfg t3
    ori t4, t3, 3
    esp.movx.w.cfg t4
    li a4, 255
    li a5, 0
    esp.zero.q q3

.Lwrite_intra_block:
    lw a0, 0(t0)
    lw a1, 4(t0)
    lw a2, 8(t0)
    write_intra_row
    write_intra_row
    write_intra_row
    write_intra_row
    write_intra_row
    write_intra_row
    write_intra_row
    write_intra_row 0
    addi t0, t0, 12
    addi t1, t1, -1
    bnez t1, .Lwrite_intra_block

    esp.movx.w.cfg t3
    ret
    .size dvd_p4_pie_write_intra_blocks, .-dvd_p4_pie_write_intra_blocks
