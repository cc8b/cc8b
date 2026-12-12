; Same public argument/result ABI; the ordinary byte argument remains unchanged.
.segment "CODE"
.align 256
.export hand, hand_end
hand:
    sec
    lda fields__arg0
    sbc #3
    sta __eb_obj_output
    sec
    lda fields__arg0
    sbc #4
    sta __eb_obj_output+1
    rts
hand_end:
