; Independent NMOS 6502 implementations of the memory-reference C expressions.
; Parameters are immutable at $20..$3f. Return A=low, X=high; the caller supplies
; binary mode (D clear). No private zero-page scratch is needed. Dynamic word reads use
; one extra hardware-stack byte to retain the low result while fetching high.
; Access order refers to logical operands, not NMOS dummy electrical bus reads.
.setcpu "6502"
.segment "CODE"

.export _ref_fixed_word, _ref_fixed_word_end
.proc _ref_fixed_word
    ; peekw($4000): low first, then high. 7 bytes, 14 cycles.
    lda a:$4000
    ldx a:$4001
    rts
.endproc
_ref_fixed_word_end:

.export _ref_wrap_word, _ref_wrap_word_end
.proc _ref_wrap_word
    ; The second address wraps in the 16-bit address space.
    lda a:$ffff
    ldx a:$0000
    rts
.endproc
_ref_wrap_word_end:

.export _ref_dynamic_word, _ref_dynamic_word_end
.proc _ref_dynamic_word
    ; The packed argument already is a valid immutable zero-page pointer.
    ; 11 bytes, 29 cycles plus one if base+1 crosses a page.
    ldy #0
    lda ($20),y
    pha
    iny
    lda ($20),y
    tax
    pla
    rts
.endproc
_ref_dynamic_word_end:

.export _ref_fixed_high, _ref_fixed_high_end
.proc _ref_fixed_high
    ; pokeh($4000, replacement); return peekw($4000).
    ; High-byte write precedes low/high reads. 12 bytes, 21 cycles.
    lda $20
    sta a:$4001
    lda a:$4000
    ldx a:$4001
    rts
.endproc
_ref_fixed_high_end:

.export _ref_wrap_high, _ref_wrap_high_end
.proc _ref_wrap_high
    lda $20
    sta a:$0000
    lda a:$ffff
    ldx a:$0000
    rts
.endproc
_ref_wrap_high_end:

.export _ref_dynamic_high, _ref_dynamic_high_end
.proc _ref_dynamic_high
    ; Address is $20/$21; replacement byte is $22. 16 bytes, 40 cycles
    ; plus one when the final high-byte load crosses a page.
    ldy #1
    lda $22
    sta ($20),y
    dey
    lda ($20),y
    pha
    iny
    lda ($20),y
    tax
    pla
    rts
.endproc
_ref_dynamic_high_end:
