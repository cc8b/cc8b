; Independent word snapshot, same static pointer-argument ABI. Capture both
; bytes before any destination write, including exact and shifted overlap.
.segment "CODE"
.export hand_snapshot, hand_snapshot_end
hand_snapshot:
    lda word_snapshot__arg0
    sta __eb_src
    lda word_snapshot__arg0+1
    sta __eb_src+1
    ldy #0
    lda (__eb_src),y
    tax
    iny
    lda (__eb_src),y
    sta __eb_obj_snapshot_output+3
    stx __eb_obj_snapshot_output+2
    rts
hand_snapshot_end:
