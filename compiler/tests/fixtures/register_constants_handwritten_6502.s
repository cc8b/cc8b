; Independent register plans. Preserve every observed status byte and each
; original data access, including writes whose values are not later consumed.
.macro entry name
    .export .ident(.concat("hand_", name)), .ident(.concat("hand_", name, "_end"))
    .ident(.concat("hand_", name)):
    lda data+2
    pha
    plp
.endmacro
.macro finish name
    php
    sta data+16
    pla
    sta data+17
    cld
    rts
    .ident(.concat("hand_", name, "_end")):
.endmacro

entry "diamond"
    lda data
    beq diamond_left
    ldx #7
    jmp diamond_join
diamond_left:
    ldx #7
diamond_join:
    lda data+1
    stx data+4
finish "diamond"

entry "loop"
    lda data
    and #15
    ora #1
    tax
    ldy #3
loop_again:
    lda data+1
    sta data+4
    dex
    bne loop_again
    sty data+5
finish "loop"

entry "steps"
    ldx #255
    ldy #0
    inx
    php
    pla
    sta data+4
    dey
    php
    pla
    sta data+5
    txa
finish "steps"

entry "transfers"
    lda data
    beq transfers_left
    ldy #7
    jmp transfers_join
transfers_left:
    ldy #7
transfers_join:
    tya
    php
    sta data+4
    pla
    sta data+5
    lda #3
    tax
    php
    pla
    sta data+6
    txa
finish "transfers"

entry "flags"
    ldx #0
    lda data
    ldy #0
    php
    pla
    sta data+4
    txa
finish "flags"

entry "changing"
    lda data
    and #15
    ora #1
    tax
    ldy #7
changing_again:
    ldy #7
    lda data+1
    sta data+4
    iny
    dex
    bne changing_again
    tya
finish "changing"

entry "edges"
    lda data
    beq edges_zero
    cmp #165
    bne edges_join
    sta data+4
    jmp edges_join
edges_zero:
    sta data+5
edges_join:
    ldx data+1
    cpx #254
    bne edges_done
    stx data+6
edges_done:
    eor data+1
finish "edges"

entry "carry"
    lda data
    cmp data+1
    bcc carry_below
    sbc data+1
    jmp carry_done
carry_below:
    sta data+4
    adc data+1
carry_done:
finish "carry"
