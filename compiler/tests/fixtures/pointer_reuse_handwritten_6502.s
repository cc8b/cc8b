; Independent byte-field kernels using the same static argument/result ABI.
; These routines preserve all argument bytes. Only compiler scratch is used.
.segment "CODE"
.export hand_or_field, hand_or_field_end
hand_or_field:
    lda or_field__arg0
    sta __eb_src
    lda or_field__arg0+1
    sta __eb_src+1
    ldy #32
    lda (__eb_src),y
    ora #$08
    sta (__eb_src),y
    rts
hand_or_field_end:

.export hand_adjacent_fields, hand_adjacent_fields_end
hand_adjacent_fields:
    lda adjacent_fields__arg0
    sta __eb_src
    lda adjacent_fields__arg0+1
    sta __eb_src+1
    ldy #4
    lda (__eb_src),y
    clc
    ldy #6
    adc (__eb_src),y
    sta adjacent_fields__result
    lda #0
    adc #0
    sta adjacent_fields__result+1
    rts
hand_adjacent_fields_end:
