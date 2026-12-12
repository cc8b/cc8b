; Independent counted-loop baselines, with immutable arguments at $20.
; Caller supplies binary mode (D clear); every routine preserves it.
; Each routine is page-aligned so loop branches have no crossing penalty.
; Source bytes are page-aligned separately. Destination starts at $4000.
.setcpu "6502"
.segment "CODE"
.export _ref_count_sum,_ref_count_sum_end
.proc _ref_count_sum
    lda #0
    sta $40
    sta $41
    ldx #0
    cpx $20
    beq done
loop:
    txa
    clc
    adc $40
    sta $40
    lda $41
    adc #0
    sta $41
    inx
    cpx $20
    bne loop
done:
    lda $40
    ldx $41
    rts
.endproc
_ref_count_sum_end:
.align $100
.export _ref_fill,_ref_fill_end
.proc _ref_fill
    ldx #0
    cpx $20
    beq done
    lda $21
loop:
    sta $4000,x
    inx
    cpx $20
    bne loop
done:
    lda $20
    ldx #0
    rts
.endproc
_ref_fill_end:
.align $100
.export _ref_copy,_ref_copy_end
.proc _ref_copy
    ldx #0
    cpx $20
    beq done
loop:
    lda source_bytes,x
    sta $4000,x
    inx
    cpx $20
    bne loop
done:
    lda $20
    ldx #0
    rts
.endproc
_ref_copy_end:
.align $100
.export _ref_sum,_ref_sum_end
.proc _ref_sum
    lda #0
    sta $40
    sta $41
    ldx #0
    cpx $20
    beq done
loop:
    lda source_bytes,x
    clc
    adc $40
    sta $40
    lda $41
    adc #0
    sta $41
    inx
    cpx $20
    bne loop
done:
    lda $40
    ldx $41
    rts
.endproc
_ref_sum_end:
.align $100
source_bytes:
.repeat 256,I
    .byte (I*73+19)&255
.endrepeat
.segment "DATA"
.res 448,0
