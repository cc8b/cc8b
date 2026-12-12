; Independent full-word count fill using whole pages followed by a tail.
; Same static ABI as measure(uint8_t *p, uint8_t value, uint16_t count).
; Arguments remain untouched; two existing zero-page bytes hold the pointer.
; Every store is ascending and a zero count performs no destination access.
.segment "CODE"
.align 256
.export hand_fill, hand_fill_end
hand_fill:
    lda measure__arg0
    sta __eb_dst
    lda measure__arg0+1
    sta __eb_dst+1
    ldy #0
    lda measure__arg1
    ldx measure__arg2+1
    beq hand_fill_tail
hand_fill_page:
    sta (__eb_dst),y
    iny
    bne hand_fill_page
    inc __eb_dst+1
    dex
    bne hand_fill_page
hand_fill_tail:
    ldx measure__arg2
    beq hand_fill_done
hand_fill_byte:
    sta (__eb_dst),y
    iny
    dex
    bne hand_fill_byte
hand_fill_done:
    rts
hand_fill_end:
