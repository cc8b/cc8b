; Independent modulo-65536 sums of an invariant word, repeated a byte count.
; Parameters: count $20, increment low/high $21/$22; result low/high A/X.
; Entry D is clear. Both routines use Y as a countdown and preserve arguments.
.setcpu "6502"
.segment "CODE"
.export _ref_stack, _ref_stack_end, _ref_stack_loop, _ref_stack_done
.export _ref_zp, _ref_zp_end, _ref_zp_loop, _ref_zp_done

; Position the stack loop across a page so both zero-trip and backedge page
; penalties are exercised. The native test derives timing from linked addresses.
.res $f0,$ea
.proc _ref_stack
    lda #0
    tax
    ldy $20
    beq done
loop:
    clc
    adc $21
    pha
    txa
    adc $22
    tax
    pla
    dey
    bne loop
done:
    rts
.endproc
_ref_stack_end:
_ref_stack_loop = _ref_stack::loop
_ref_stack_done = _ref_stack::done

; One private zero-page byte avoids PLA's fourth cycle. Two extra instruction
; bytes buy one cycle per iteration; initialization and zero-trip cost are equal.
.align $100
.proc _ref_zp
    lda #0
    tax
    ldy $20
    beq done
loop:
    clc
    adc $21
    sta $40
    txa
    adc $22
    tax
    lda $40
    dey
    bne loop
done:
    rts
.endproc
_ref_zp_end:
_ref_zp_loop = _ref_zp::loop
_ref_zp_done = _ref_zp::done
