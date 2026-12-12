; Independent memory-ABI reference for guarded input[index].high.
; The field bias belongs in the absolute operand, not in the index arithmetic.
.segment "CODE"
.export hand_field_high, hand_field_high_end
hand_field_high:
    lda field_high__arg0
    cmp #6
    bcs field_outside
    asl a
    tay
    lda input+1,y
    sta field_high__result
    rts
field_outside:
    lda #$ff
    sta field_high__result
    rts
hand_field_high_end:
