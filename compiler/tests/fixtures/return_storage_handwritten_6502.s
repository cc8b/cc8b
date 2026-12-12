; Independent byte arithmetic, same static C aggregate-argument/result ABI.
; Each lane wraps independently. These demonstrate feasible costs only.
.segment "CODE"
.ifdef add_lanes__arg0
.export hand_add_lanes, hand_add_lanes_end
hand_add_lanes:
    clc
    lda add_lanes__arg0
    adc add_lanes__arg1
    sta add_lanes__result
    clc
    lda add_lanes__arg0+1
    adc add_lanes__arg1+1
    sta add_lanes__result+1
    rts
hand_add_lanes_end:
.endif

.ifdef quantize_lanes__arg0
.export hand_quantize_lanes, hand_quantize_lanes_end
hand_quantize_lanes:
    lda quantize_lanes__arg0
    lsr a
    lsr a
    clc
    adc #$40
    sta quantize_lanes__result
    lda quantize_lanes__arg0+1
    lsr a
    lsr a
    lsr a
    lsr a
    clc
    adc #$80
    sta quantize_lanes__result+1
    rts
hand_quantize_lanes_end:
.endif
