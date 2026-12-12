; Independent NMOS 6502 references for ordinary fixed-width C functions.
; Arguments occupy $20 onward. Byte result is A; D is clear on entry.
; CMP supplies C directly to ADC/SBC. No scratch or stack storage is needed.
.setcpu "6502"
.segment "CODE"
.export _add_below, _add_below_end
.export _subtract_at_least, _subtract_at_least_end
.export _guarded_sum, _guarded_sum_end

; Force the first taken branch across a page: PC after BCS is $80fe and
; its destination is $8100. The test derives the penalty from linked symbols.
.res $f8, $ea
.proc _add_below
    lda $20
    cmp $21
    bcs @done
    adc $22
@done:
    rts
.endproc
_add_below_end:

.proc _subtract_at_least
    lda $20
    cmp $21
    bcc @done
    sbc $22
@done:
    rts
.endproc
_subtract_at_least_end:

.proc _guarded_sum
    lda $20
    cmp $21
    bcc @sum
    sbc $21
    rts
@sum:
    adc $21
    rts
.endproc
_guarded_sum_end:
