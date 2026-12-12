; Public memory ABI; two private arguments arrive in A/X, result in A.
.segment "CODE"
.export hand,hand_end
hand:
    lda invoke__arg0
    ldx invoke__arg1
    jsr hand_leaf
    sta port
    lda invoke__arg1
    ldx invoke__arg0
    jsr hand_leaf
    sta port+1
    lda invoke__arg0
    ldx invoke__arg1
    jsr hand_leaf
    sta port+2
    lda invoke__arg1
    ldx invoke__arg0
    jsr hand_leaf
    sta port+3
    rts
hand_leaf:
    sta combine__arg0
    stx combine__arg1
    and #1
    beq hand_xor
    lda combine__arg0
    clc
    adc combine__arg1
    rts
hand_xor:
    lda combine__arg0
    eor combine__arg1
    rts
hand_end:
