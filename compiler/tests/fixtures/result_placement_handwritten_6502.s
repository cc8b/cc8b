; Independent scalar arithmetic, same static argument/result ABI as generated C.
.segment "CODE"
.align 256
.export hand, hand_end
.ifdef r2_add__arg0
hand:
    clc
    lda r2_add__arg0
    adc r2_add__arg1
    sta r2_add__result
    lda r2_add__arg0+1
    adc r2_add__arg1+1
    sta r2_add__result+1
    rts
hand_end:
.endif
.ifdef r2_xor__arg0
hand:
    lda r2_xor__arg0
    eor r2_xor__arg1
    sta r2_xor__result
    lda r2_xor__arg0+1
    eor r2_xor__arg1+1
    sta r2_xor__result+1
    rts
hand_end:
.endif
.ifdef s2_add__arg0
hand:
    clc
    lda s2_add__arg0
    adc s2_add__arg1
    sta __eb_obj_g2
    lda s2_add__arg0+1
    adc s2_add__arg1+1
    sta __eb_obj_g2+1
    rts
hand_end:
.endif
.ifdef r4_sub__arg0
hand:
    sec
    lda r4_sub__arg0
    sbc r4_sub__arg1
    sta r4_sub__result
    lda r4_sub__arg0+1
    sbc r4_sub__arg1+1
    sta r4_sub__result+1
    lda r4_sub__arg0+2
    sbc r4_sub__arg1+2
    sta r4_sub__result+2
    lda r4_sub__arg0+3
    sbc r4_sub__arg1+3
    sta r4_sub__result+3
    rts
hand_end:
.endif
