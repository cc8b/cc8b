; Identical public memory ABI; last private byte argument and result use A.
.segment "CODE"
.export hand,hand_end
hand:
    lda arg_invoke__arg0
    sta combine_byte__arg0
    lda arg_invoke__arg1
    jsr hand_combine
    sta arg_invoke__result
    lda arg_invoke__arg1
    sta combine_byte__arg0
    lda arg_invoke__arg0
    jsr hand_combine
    sta arg_invoke__result+1
    rts
hand_combine:
    sta combine_byte__arg1
    lda combine_byte__arg0
    and #1
    beq hand_xor
    lda combine_byte__arg0
    clc
    adc combine_byte__arg1
    rts
hand_xor:
    lda combine_byte__arg0
    eor combine_byte__arg1
    rts
hand_end:
