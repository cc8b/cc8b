; Independent commutative instruction-selection references. Both C operands
; are evaluated in their original order, but the second remains in A for the
; operation. Scratch uses absolute RAM, matching the compiler's frame storage.
.segment "BSS"
hand_select_left: .res 1
.segment "CODE"
.export hand_select_add, hand_select_add_end
.export hand_select_and, hand_select_and_end
.export hand_select_or, hand_select_or_end
.export hand_select_xor, hand_select_xor_end
hand_select_add:
    lda select_add__arg0
    eor #$81
    sta hand_select_left
    lda select_add__arg1
    eor #$42
    clc
    adc hand_select_left
    sta select_add__result
    rts
hand_select_add_end:
hand_select_and:
    lda select_and__arg0
    eor #$81
    sta hand_select_left
    lda select_and__arg1
    eor #$42
    and hand_select_left
    sta select_and__result
    rts
hand_select_and_end:
hand_select_or:
    lda select_or__arg0
    eor #$81
    sta hand_select_left
    lda select_or__arg1
    eor #$42
    ora hand_select_left
    sta select_or__result
    rts
hand_select_or_end:
hand_select_xor:
    lda select_xor__arg0
    eor #$81
    sta hand_select_left
    lda select_xor__arg1
    eor #$42
    eor hand_select_left
    sta select_xor__result
    rts
hand_select_xor_end:
