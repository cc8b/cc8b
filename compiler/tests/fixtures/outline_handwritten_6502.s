; Same public memory ABI and volatile write sequence. Shared leaf has no
; additional register or flag clobbers. Its JSR/RTS costs twelve cycles.
.segment "CODE"
.export hand_begin,hand_end
hand_begin:
.export hand0
hand0:
    jsr hand_leaf
    sta mirror0__result
    rts
.export hand1
hand1:
    jsr hand_leaf
    eor #1
    sta mirror1__result
    rts
.export hand2
hand2:
    jsr hand_leaf
    eor #2
    sta mirror2__result
    rts
.export hand3
hand3:
    jsr hand_leaf
    eor #3
    sta mirror3__result
    rts
.export hand4
hand4:
    jsr hand_leaf
    eor #4
    sta mirror4__result
    rts
.export hand5
hand5:
    jsr hand_leaf
    eor #5
    sta mirror5__result
    rts
.export hand6
hand6:
    jsr hand_leaf
    eor #6
    sta mirror6__result
    rts
.export hand7
hand7:
    jsr hand_leaf
    eor #7
    sta mirror7__result
    rts
hand_leaf:
    lda mirror0__arg0
    sta __eb_obj_cells+0
    sta __eb_obj_cells+1
    sta __eb_obj_cells+2
    sta __eb_obj_cells+3
    rts
hand_end:

; Test-only observation adapters. The selected payload's A/X/Y and every
; architectural status bit survive its additional JSR/RTS. Decimal mode is
; restored before returning to the compiler's binary-mode public ABI.
.export flags_generated,flags_hand
flags_generated:
    lda __eb_obj_cells+1
    pha
    ldx #$55
    ldy #$aa
    plp
    jsr __eb_fn_mirror0
    php
    sta __eb_obj_cells
    stx __eb_obj_cells+1
    sty __eb_obj_cells+2
    pla
    cld
    sta __eb_obj_cells+3
    rts
flags_hand:
    lda __eb_obj_cells+1
    pha
    ldx #$55
    ldy #$aa
    plp
    jsr hand0
    php
    sta __eb_obj_cells
    stx __eb_obj_cells+1
    sty __eb_obj_cells+2
    pla
    cld
    sta __eb_obj_cells+3
    rts
