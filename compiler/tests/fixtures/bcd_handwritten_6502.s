; Independent exact Z80 ADD/ADC + DAA arithmetic in 6502 binary mode.
; The half carry is (left XOR right XOR binary_sum) bit four. X saves
; binary/final carry while Y holds the independently selected correction.
; Same argument/result storage as the C add8/add16/add24/add32 wrappers.
.segment "ZEROPAGE"
hand_bcd_raw: .res 1

.macro HAND_BCD_BYTE left, right, result
    .local binary_clear, low_adjust, low_clear, low_ready, high_adjust, high_ready
    ldx #0
    lda left
    adc right
    sta hand_bcd_raw
    bcc binary_clear
    inx
binary_clear:
    eor left
    eor right
    and #$10
    bne low_adjust
    lda hand_bcd_raw
    and #$0f
    cmp #$0a
    bcc low_clear
low_adjust:
    ldy #$06
    bne low_ready
low_clear:
    ldy #0
low_ready:
    cpx #1
    beq high_adjust
    lda hand_bcd_raw
    cmp #$9a
    bcc high_ready
high_adjust:
    tya
    ora #$60
    tay
    ldx #1
high_ready:
    tya
    clc
    adc hand_bcd_raw
    sta result
    cpx #1
.endmacro

.segment "CODE"
.align 256
.export hand_add8, hand_add8_end
hand_add8:
    clc
    HAND_BCD_BYTE add8__arg0, add8__arg1, add8__result
    rts
hand_add8_end:

.align 256
.export hand_add16, hand_add16_end
hand_add16:
    clc
    HAND_BCD_BYTE add16__arg0, add16__arg1, add16__result
    HAND_BCD_BYTE add16__arg0+1, add16__arg1+1, add16__result+1
    rts
hand_add16_end:

.align 256
.export hand_add24, hand_add24_end
hand_add24:
    clc
    HAND_BCD_BYTE add24__arg0, add24__arg1, add24__result
    HAND_BCD_BYTE add24__arg0+1, add24__arg1+1, add24__result+1
    HAND_BCD_BYTE add24__arg0+2, add24__arg1+2, add24__result+2
    lda #0
    sta add24__result+3
    rts
hand_add24_end:

.align 256
.export hand_add32, hand_add32_end
hand_add32:
    clc
    HAND_BCD_BYTE add32__arg0, add32__arg1, add32__result
    HAND_BCD_BYTE add32__arg0+1, add32__arg1+1, add32__result+1
    HAND_BCD_BYTE add32__arg0+2, add32__arg1+2, add32__result+2
    HAND_BCD_BYTE add32__arg0+3, add32__arg1+3, add32__result+3
    rts
hand_add32_end:
