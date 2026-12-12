; Independent NMOS 6502 references, using the generated static argument/result
; slots. Both leave argument storage untouched and return with binary mode.
.export hand_pack_three, hand_pack_three_end
hand_pack_three:
    lda pack_three__arg0
    sta pack_three__result
    lda pack_three__arg1
    sta pack_three__result+1
    lda pack_three__arg2
    sta pack_three__result+2
    lda #0
    sta pack_three__result+3
    rts
hand_pack_three_end:
.export hand_boolean_store, hand_boolean_store_end
hand_boolean_store:
    lda boolean_store__arg1
    sta __eb_dst
    lda boolean_store__arg1+1
    sta __eb_dst+1
    ldy #0
    lda boolean_store__arg0
    cmp #1
    lda #0
    rol a
    eor #1
    sta (__eb_dst),y
    rts
hand_boolean_store_end:
