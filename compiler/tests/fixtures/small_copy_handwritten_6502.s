; Independent forward byte copy: nonzero X count, source/destination words.
; Y stays zero so incrementing the pointers preserves the original bus
; addressing even at page crossings and the $FFFF->$0000 boundary.
.segment "CODE"
.export hand_small_copy, hand_small_copy_end
hand_small_copy:
    ldy #0
@byte:
    lda (__eb_src),y
    sta (__eb_dst),y
    inc __eb_src
    bne @source_ready
    inc __eb_src+1
@source_ready:
    inc __eb_dst
    bne @destination_ready
    inc __eb_dst+1
@destination_ready:
    dex
    bne @byte
    rts
hand_small_copy_end:
