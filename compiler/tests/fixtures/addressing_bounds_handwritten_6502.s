; Same public memory ABI as ordinary(index). A pair occupies two bytes.
; The explicit guard proves the absolute,Y access stays inside input[6].
.segment "CODE"
.export hand_ordinary, hand_ordinary_end
hand_ordinary:
    lda ordinary__arg0
    cmp #6
    bcs outside
    asl a
    tay
    lda input,y
    sta ordinary__result
    rts
outside:
    lda #$ff
    sta ordinary__result
    rts
hand_ordinary_end:
