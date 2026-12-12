; Independent memory-ABI kernels. Scratch lives in ordinary absolute RAM,
; just like the generated frame bytes; neither kernel receives extra zero page.
.segment "BSS"
hand_register_rhs: .res 1
hand_register_middle: .res 1

.segment "CODE"
.export hand_mix, hand_mix_end, hand_pressure, hand_pressure_end
.export hand_mix_commuted, hand_mix_commuted_end
.export hand_pressure_commuted, hand_pressure_commuted_end
hand_mix:
    lda mix__arg0
    eor #$81
    tax
    lda mix__arg1
    eor #$42
    sta hand_register_rhs
    clc
    txa
    adc hand_register_rhs
    sta mix__result
    rts
hand_mix_end:

; Both saved values overlap: X holds the first operand while Y holds the
; second. The third operand must be in RAM for the 6502's memory-only ADC.
hand_pressure:
    lda pressure__arg0
    eor #$81
    tax
    lda pressure__arg1
    eor #$42
    tay
    lda pressure__arg2
    eor #$24
    sta hand_register_rhs
    clc
    tya
    adc hand_register_rhs
    sta hand_register_middle
    clc
    txa
    adc hand_register_middle
    sta pressure__result
    rts
hand_pressure_end:

; A separate best-order reference commutes unsigned addition. Register
; allocation alone does not select this expression order, so keep it separate
; from the X/Y reference rather than calling generated-order code optimal.
hand_mix_commuted:
    lda mix__arg0
    eor #$81
    sta hand_register_rhs
    lda mix__arg1
    eor #$42
    clc
    adc hand_register_rhs
    sta mix__result
    rts
hand_mix_commuted_end:

hand_pressure_commuted:
    lda pressure__arg0
    eor #$81
    sta hand_register_rhs
    lda pressure__arg1
    eor #$42
    sta hand_register_middle
    lda pressure__arg2
    eor #$24
    clc
    adc hand_register_middle
    clc
    adc hand_register_rhs
    sta pressure__result
    rts
hand_pressure_commuted_end:
