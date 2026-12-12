; Independent reference routines for arithmetic inside a real branch.
; Caller supplies binary mode (D clear); every routine preserves it.
; Inputs are immutable at $20; word results use A/X. Only $40 is scratch.
; References are page-aligned so their internal branches do not cross pages.
.setcpu "6502"
.segment "CODE"
.export _gated_mul3, _gated_mul3_end
.proc _gated_mul3
    lda $22
    beq skipped
    ; Form 2*x, then add the original x with full carry.
    lda $20
    asl a
    tay
    lda $21
    rol a
    sta $40
    tya
    clc
    adc $20
    tay
    lda $40
    adc $21
    tax
    tya
    rts
skipped:
    lda #7
    ldx #0
    rts
.endproc
_gated_mul3_end:
.align $100
.export _gated_shift, _gated_shift_end
.proc _gated_shift
    lda $23
    beq skipped
    lda $20
    sta $40
    lda $21
    ldx $22
    beq done
loop:
    lsr a
    ror $40
    dex
    bne loop
done:
    tax
    lda $40
    rts
skipped:
    lda #7
    ldx #0
    rts
.endproc
_gated_shift_end:
.align $100
.export _gated_tradeoff, _gated_tradeoff_end
.proc _gated_tradeoff
    lda $22
    beq skipped
    ; 32767*x == (x&1)*32768 - x modulo 65536. This independent
    ; algebraic construction does not follow a coefficient addition chain.
    lda $20
    and #1
    lsr a
    lda #0
    ror a
    sta $40
    sec
    lda #0
    sbc $20
    tay
    lda $40
    sbc $21
    tax
    tya
    rts
skipped:
    lda #7
    ldx #0
    rts
.endproc
_gated_tradeoff_end:
