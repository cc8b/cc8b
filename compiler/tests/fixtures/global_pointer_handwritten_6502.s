; Independent private ABI: pointer in global_fields__arg0, byte value in A.
; X preserves the value while installing the pointer; each destination byte is
; written once in ascending order. No assumption about source/target aliases.
.segment "CODE"
.export hand_global_fields, hand_global_fields_end, test_global_fields, test_hand_global_fields
hand_global_fields:
    tax
    beq done
    lda global_fields__arg0
    sta __eb_src
    lda global_fields__arg0+1
    sta __eb_src+1
    txa
    ldy #0
    sta (__eb_src),y
    iny
    sta (__eb_src),y
    iny
    sta (__eb_src),y
    iny
    sta (__eb_src),y
    iny
    sta (__eb_src),y
    iny
    sta (__eb_src),y
    iny
    sta (__eb_src),y
    iny
    sta (__eb_src),y
done:
    rts
hand_global_fields_end:

; Test-only thunks establish A from the saved argument, identically for both.
test_global_fields:
    lda global_fields__arg1
    jmp global_fields
test_hand_global_fields:
    lda global_fields__arg1
    jmp hand_global_fields
