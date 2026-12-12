; Independent unsigned 8-by-8 -> 16 multiplication. The multiplier initially
; occupies the low product byte; each iteration inserts one partial-product
; bit while extracting the next multiplier bit. Arguments remain untouched.
; Same static argument/result ABI as the C function named measure.
; No zero-page or hardware-stack temporary storage is needed.
;
; 30 bytes. With this aligned entry, every internal branch stays on its page:
; 155 + 5*popcount(rhs) NMOS 6502 cycles, including the final RTS.
.segment "CODE"
.align 256
.export hand_widening_mul, hand_widening_mul_end
hand_widening_mul:
    lda measure__arg1
    sta measure__result
    lda #0
    ldx #8
    lsr measure__result
hand_widening_mul_loop:
    bcc hand_widening_mul_shift
    clc
    adc measure__arg0
hand_widening_mul_shift:
    ror a
    ror measure__result
    dex
    bne hand_widening_mul_loop
    sta measure__result+1
    rts
hand_widening_mul_end:
