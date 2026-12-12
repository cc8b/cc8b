; Independent four-byte snapshot. A/X retain the endpoints; ordinary RAM
; holds the middle bytes until every source byte has been captured.
.segment "BSS"
hand_dword_middle: .res 2
.segment "CODE"
.export hand_dword_snapshot, hand_dword_snapshot_end
hand_dword_snapshot:
    lda dword_snapshot__arg0
    sta __eb_src
    lda dword_snapshot__arg0+1
    sta __eb_src+1
    ldy #0
    lda (__eb_src),y
    tax
    iny
    lda (__eb_src),y
    sta hand_dword_middle
    iny
    lda (__eb_src),y
    sta hand_dword_middle+1
    iny
    lda (__eb_src),y
    sta __eb_obj_dword_output+7
    stx __eb_obj_dword_output+4
    lda hand_dword_middle
    sta __eb_obj_dword_output+5
    lda hand_dword_middle+1
    sta __eb_obj_dword_output+6
    rts
hand_dword_snapshot_end:
