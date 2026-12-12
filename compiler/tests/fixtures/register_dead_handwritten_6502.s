; Handwritten results of four conservative dead CPU-write rounds. Every user
; memory read and status observation remains, including unused loaded values.
; The wrappers make carry, overflow, N/Z, decimal and interrupt flags observable.
.macro enter_case
    lda data+2
    pha
    plp
.endmacro
.macro leave_case
    php
    sta data+16
    pla
    sta data+17
    cld
    rts
.endmacro

.export hand_chain, hand_chain_end
hand_chain:
    enter_case
    lda data
    lda data+1
    leave_case
hand_chain_end:

.export hand_carry_overflow, hand_carry_overflow_end
hand_carry_overflow:
    enter_case
    lda data
    adc data+1
    lda #0
    leave_case
hand_carry_overflow_end:

.export hand_carry_branch, hand_carry_branch_end
hand_carry_branch:
    enter_case
    lda data
    cmp data+1
    lda #0
    bcc @clear
    lda #1
@clear:
    leave_case
hand_carry_branch_end:

.export hand_overflow_branch, hand_overflow_branch_end
hand_overflow_branch:
    enter_case
    lda data
    adc data+1
    lda #0
    bvc @clear
    lda #1
@clear:
    leave_case
hand_overflow_branch_end:

.export hand_negative_branch, hand_negative_branch_end
hand_negative_branch:
    enter_case
    lda data
    tax
    bmi @minus
    lda data+1
    jmp @join
@minus:
@join:
    lda #0
    leave_case
hand_negative_branch_end:

.export hand_loop, hand_loop_end
hand_loop:
    enter_case
    lda data+1
    and #15
    ora #1
    tay
@loop:
    dey
    bne @loop
    lda data
    leave_case
hand_loop_end:

.export hand_read, hand_read_end
hand_read:
    enter_case
    lda data
    ldx data+1
    lda #0
    leave_case
hand_read_end:

.export hand_decimal, hand_decimal_end
hand_decimal:
    enter_case
    sed
    lda data
    php
    pla
    sta data+18
    cld
    lda data+1
    leave_case
hand_decimal_end:

.export hand_interrupt, hand_interrupt_end
hand_interrupt:
    enter_case
    sei
    cli
    lda data
    leave_case
hand_interrupt_end:

.export hand_arithmetic, hand_arithmetic_end
hand_arithmetic:
    enter_case
    lda data
    clc ; its ADC dependency disappears on round four; a fifth could remove it
    lda data+1
    clc
    clv
    leave_case
hand_arithmetic_end:
