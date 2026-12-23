; Independent call_middle semantics, using the same private ABI and preserving
; both input-pointer slots. X keeps value; pointers may overlap arbitrarily.
.segment "CODE"
.export hand_call_middle, hand_call_middle_end, test_call_middle, test_hand_call_middle
hand_call_middle:
    tax
    beq done
    ; All calls put p at call_data+248 or call_data+255. Match the
    ; selected private slot width, including the cost of decoding it.
.if call_middle__arg1 - call_middle__arg0 = 1
    clc
    lda call_middle__arg0
    adc #<(__eb_obj_call_data+248)
    sta __eb_src
    lda #>(__eb_obj_call_data+248)
    adc #0
.else
    lda call_middle__arg0
    sta __eb_src
    lda call_middle__arg0+1
.endif
    sta __eb_src+1
    lda call_middle__arg1
    sta __eb_dst
    lda call_middle__arg1+1
    sta __eb_dst+1
    txa
    ldy #0
    sta (__eb_src),y
    iny
    sta (__eb_src),y
    clc
    adc #1
    ldy #2
    sta (__eb_dst),y
    sta __eb_tmp
    dey
    lda (__eb_src),y
    clc
    adc __eb_tmp
    ldy #3
    sta (__eb_src),y
    txa
    eor #$81
    iny
    sta (__eb_src),y
    ldy #0
    lda (__eb_src),y
    ldy #3
    clc
    adc (__eb_src),y
    ldy #5
    sta (__eb_src),y
done:
    rts
hand_call_middle_end:

test_call_middle:
    lda call_middle__arg2
    jmp call_middle
test_hand_call_middle:
    lda call_middle__arg2
    jmp hand_call_middle
