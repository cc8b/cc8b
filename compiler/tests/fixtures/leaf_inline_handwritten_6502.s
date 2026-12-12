; Independent same-ABI implementation of measure(x) = uint8_t(x + 7).
.segment "CODE"
.export hand_measure, hand_measure_end
hand_measure:
    clc
    lda measure__arg0
    adc #7
    sta measure__result
    rts
hand_measure_end:
