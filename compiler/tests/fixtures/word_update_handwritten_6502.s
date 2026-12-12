; Independent direct-counter kernels, same allocated globals and void ABI.
; Align only these reference routines so branch page penalties are unambiguous.
.align 256
.export hand_inc16, hand_inc16_end, hand_dec16, hand_dec16_end
.export hand_inc32, hand_inc32_end, hand_dec32, hand_dec32_end
hand_inc16:
    inc __eb_obj_words+2
    bne :+
    inc __eb_obj_words+3
:   rts
hand_inc16_end:
hand_dec16:
    lda __eb_obj_words+2
    bne :+
    dec __eb_obj_words+3
:   dec __eb_obj_words+2
    rts
hand_dec16_end:
hand_inc32:
    inc __eb_obj_longs+4
    bne :+
    inc __eb_obj_longs+5
    bne :+
    inc __eb_obj_longs+6
    bne :+
    inc __eb_obj_longs+7
:   rts
hand_inc32_end:
hand_dec32:
    lda __eb_obj_longs+4
    bne @low
    lda __eb_obj_longs+5
    bne @middle
    lda __eb_obj_longs+6
    bne @upper
    dec __eb_obj_longs+7
@upper:
    dec __eb_obj_longs+6
@middle:
    dec __eb_obj_longs+5
@low:
    dec __eb_obj_longs+4
    rts
hand_dec32_end:
