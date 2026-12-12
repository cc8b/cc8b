; Independent NMOS 6502 references, written for the C expressions in carry.rs.
; Arguments start at $20; A/X return a little-endian word. D is clear on entry.
.setcpu "6502"
.segment "CODE"
.export _ref_guarded_sum, _ref_guarded_sum_end
.export _ref_carry_word, _ref_carry_word_end
.export _ref_carry_loop, _ref_carry_loop_end

; CMP supplies the carry input for either arithmetic arm directly.
.proc _ref_guarded_sum
    lda $20
    cmp $21
    bcc @sum
    sbc $21
    rts
@sum:
    adc $21
    rts
.endproc
_ref_guarded_sum_end:

; Only the low-byte addition establishes carry; the high byte consumes it.
.proc _ref_carry_word
    lda $20
    clc
    adc $22
    tay
    lda $21
    adc $23
    tax
    tya
    rts
.endproc
_ref_carry_word_end:

; Loop counter and scratch are bytes. Each addition propagates low carry into
; the high byte and deliberately forgets overflow beyond the 16-bit result.
.proc _ref_carry_loop
    lda $20
    sta $40
    lda $21
    sta $41
    ldy $22
    beq @done
@loop:
    lda $40
    clc
    adc #1
    sta $40
    lda $41
    adc #1
    sta $41
    dey
    bne @loop
@done:
    lda $40
    ldx $41
    rts
.endproc
_ref_carry_loop_end:
