; Independent select_register with the same static pointer-argument/word-result ABI.
; State bytes: busy, slot, reads-low, reads-high. No input flag ABI.
.segment "CODE"
.align 256
.export hand_select_register, hand_select_register_end
hand_select_register:
    lda select_register__arg0
    sta __eb_src
    lda select_register__arg0+1
    sta __eb_src+1
    ldy #0
    lda (__eb_src),y
    bne hand_register_unavailable
    iny
    lda (__eb_src),y
    cmp #255
    beq hand_register_unavailable
    asl a
    tax
    iny
    lda (__eb_src),y
    clc
    adc #1
    sta (__eb_src),y
    iny
    lda (__eb_src),y
    adc #0
    sta (__eb_src),y
    txa
    clc
    adc #$c0
    sta select_register__result
    lda #$12
    adc #0
    sta select_register__result+1
    rts
hand_register_unavailable:
    lda #0
    sta select_register__result
    sta select_register__result+1
    rts
hand_select_register_end:
