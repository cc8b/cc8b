; Identical public static argument/result ABI; private helper returns low A/high X.
.segment "CODE"
.export hand,hand_end
hand:
    lda invoke__arg0
    sta adjust__arg0
    lda invoke__arg0+1
    sta adjust__arg0+1
    jsr hand_adjust
    sta invoke__result
    stx invoke__result+1
    rts
hand_adjust:
    ldx adjust__arg0+1
    bmi hand_negative
    lda adjust__arg0
    clc
    adc #1
    bcc hand_done
    inx
hand_done:
    rts
hand_negative:
    txa
    eor #$55
    tax
    lda adjust__arg0
    eor #$aa
    rts
hand_end:
