; Independent fixed-coefficient algorithms with the same argument/result slots.
; Arguments remain untouched. No CPU flags or registers are return values.
.segment "CODE"
.align 256
.ifdef b3__arg0
.export hand, hand_end
hand:
    lda b3__arg0
    asl a
    clc
    adc b3__arg0
    sta b3__result
    rts
hand_end:
.endif
.ifdef b7__arg0
.export hand, hand_end
hand:
    lda b7__arg0
    asl a
    asl a
    asl a
    sec
    sbc b7__arg0
    sta b7__result
    rts
hand_end:
.endif
.ifdef b255__arg0
.export hand, hand_end
hand:
    lda #0
    sec
    sbc b255__arg0
    sta b255__result
    rts
hand_end:
.endif
.ifdef w3__arg0
.export hand, hand_end
hand:
    lda w3__arg0
    asl a
    sta w3__result
    lda w3__arg0+1
    rol a
    sta w3__result+1
    clc
    lda w3__arg0
    adc w3__result
    sta w3__result
    lda w3__arg0+1
    adc w3__result+1
    sta w3__result+1
    rts
hand_end:
.endif
.ifdef w5__arg0
.export hand, hand_end
hand:
    lda w5__arg0
    asl a
    sta w5__result
    lda w5__arg0+1
    rol a
    sta w5__result+1
    asl w5__result
    rol w5__result+1
    clc
    lda w5__arg0
    adc w5__result
    sta w5__result
    lda w5__arg0+1
    adc w5__result+1
    sta w5__result+1
    rts
hand_end:
.endif
.ifdef wide3__arg0
.export hand, hand_end
hand:
    lda wide3__arg0
    asl a
    tax
    lda #0
    rol a
    tay
    txa
    clc
    adc wide3__arg0
    sta wide3__result
    tya
    adc #0
    sta wide3__result+1
    rts
hand_end:
.endif
.ifdef wide6__arg0
.export hand, hand_end
hand:
    lda wide6__arg0
    asl a
    tax
    lda #0
    rol a
    tay
    txa
    clc
    adc wide6__arg0
    sta wide6__result
    tya
    adc #0
    asl wide6__result
    rol a
    sta wide6__result+1
    rts
hand_end:
.endif
