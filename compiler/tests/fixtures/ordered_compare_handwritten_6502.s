; Same static C parameter/result ABI. Result is canonical 0 or 1.
.segment "CODE"
.ifdef less_u8__arg0
.align 256
.export hand_less_u8, hand_less_u8_end
hand_less_u8:
    lda less_u8__arg0
    cmp less_u8__arg1
    lda #0
    rol a
    eor #1
    sta less_u8__result
    rts
hand_less_u8_end:
.endif

.ifdef less_i16__arg0
.align 256
.export hand_less_i16, hand_less_i16_end
hand_less_i16:
    lda less_i16__arg1+1
    eor #$80
    sta __eb_tmp
    lda less_i16__arg0+1
    eor #$80
    cmp __eb_tmp
    bne hand_less_i16_ready
    lda less_i16__arg0
    cmp less_i16__arg1
hand_less_i16_ready:
    lda #0
    rol a
    eor #1
    sta less_i16__result
    rts
hand_less_i16_end:
.endif
