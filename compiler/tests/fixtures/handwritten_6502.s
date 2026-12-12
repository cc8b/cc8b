; Independently designed NMOS 6502 reference kernels for differential tests.
; These are source-level arithmetic derivations, not saved compiler output.
; ABI: immutable packed arguments $20..$3f; result A or low A/high X;
; A/X/Y and arithmetic flags clobbered; private scratch starts at $40.
; The caller supplies binary mode (D clear); routines preserve it.
; Each end label excludes alignment padding from the measured code size.
; Cycle counts include RTS, exclude the caller's JSR, and assume RAM.
; Shift counts are 0..15, matching the defined domain of the corresponding C.

.setcpu "6502"
.segment "CODE"

.export _ref_add8, _ref_add8_end
.proc _ref_add8
    ; Low byte of the promoted sum: discard the outgoing carry. 6 B, 14 cycles.
    lda $20
    clc
    adc $21
    rts
.endproc
_ref_add8_end:

.export _ref_sub8, _ref_sub8_end
.proc _ref_sub8
    ; SEC supplies the no-borrow input; the low byte is subtraction mod 256.
    ; 6 B, 14 cycles, no scratch.
    lda $20
    sec
    sbc $21
    rts
.endproc
_ref_sub8_end:

.export _ref_average8, _ref_average8_end
.proc _ref_average8
    ; Sum ranges 0..510. Carry is bit eight, so ROR divides the full nine-bit
    ; sum by two, preserving the overflow that an eight-bit LSR would lose.
    ; 7 B, 16 cycles, no scratch.
    lda $20
    clc
    adc $21
    ror a
    rts
.endproc
_ref_average8_end:

.export _ref_mix8, _ref_mix8_end
.proc _ref_mix8
    ; (a XOR b) OR ((a AND b) / 2). Both intermediates fit a byte; keep the
    ; shifted intersection in one private byte while computing the XOR.
    ; 14 B, 26 cycles, one scratch byte.
    lda $20
    and $21
    lsr a
    sta $40
    lda $20
    eor $21
    ora $40
    rts
.endproc
_ref_mix8_end:

.export _ref_invert8, _ref_invert8_end
.proc _ref_invert8
    ; Only the low eight complemented bits survive the C return conversion.
    ; 5 B, 11 cycles, no scratch.
    lda $20
    eor #$ff
    rts
.endproc
_ref_invert8_end:

.export _ref_scale3, _ref_scale3_end
.proc _ref_scale3
    ; 3*x = 2*x+x modulo 256. Clear ASL's discarded carry before the add.
    ; 7 B, 16 cycles, no scratch.
    lda $20
    asl a
    clc
    adc $20
    rts
.endproc
_ref_scale3_end:

.export _ref_blend8, _ref_blend8_end
.proc _ref_blend8
    ; Join the high nibble of a to the low nibble of b. 13 B, 22 cycles.
    lda $20
    and #$f0
    sta $40
    lda $21
    and #$0f
    ora $40
    rts
.endproc
_ref_blend8_end:

.export _ref_add16, _ref_add16_end
.proc _ref_add16
    ; Carry links the two little-endian additions. Y saves the low result
    ; while A computes the high result; no zero-page scratch is needed.
    ; 13 B, 26 cycles.
    clc
    lda $20
    adc $22
    tay
    lda $21
    adc $23
    tax
    tya
    rts
.endproc
_ref_add16_end:

.export _ref_sub16, _ref_sub16_end
.proc _ref_sub16
    ; Same register allocation as addition; propagate no-borrow through SBC.
    ; 13 B, 26 cycles, no scratch.
    sec
    lda $20
    sbc $22
    tay
    lda $21
    sbc $23
    tax
    tya
    rts
.endproc
_ref_sub16_end:

; Keep loop branch source and target in one page so the independently derived
; cycle formula is not changed by the preceding routines' sizes.
.align $100
.export _ref_multiply16, _ref_multiply16_end
.proc _ref_multiply16
    ; Binary long multiplication: for each multiplier bit, conditionally add
    ; the current multiplicand, then double the multiplicand. A holds the
    ; low running result, $44 the high result, X counts bits, and Y saves A
    ; only during a high-byte addition. Inputs are copied, never shifted in place.
    ; Five scratch bytes; 49 B; 487 + 17*popcount(b) cycles.
    lda $20
    sta $40
    lda $21
    sta $41
    lda $22
    sta $42
    lda $23
    sta $43
    lda #0
    sta $44
    ldx #16
loop:
    lsr $43
    ror $42
    bcc skip_add
    clc
    adc $40
    tay
    lda $44
    adc $41
    sta $44
    tya
skip_add:
    asl $40
    rol $41
    dex
    bne loop
    ldx $44
    rts
.endproc
_ref_multiply16_end:

.align $100
.export _ref_left16, _ref_left16_end
.proc _ref_left16
    ; Keep the low half in A and rotate its outgoing carry into the saved
    ; high half. X is the count until the final return. One scratch byte.
    ; 19 B; count=0: 24 cycles; count>0: 22+12*count cycles.
    lda $21
    sta $40
    lda $20
    ldx $22
    beq done
loop:
    asl a
    rol $40
    dex
    bne loop
done:
    ldx $40
    rts
.endproc
_ref_left16_end:

.align $100
.export _ref_right16, _ref_right16_end
.proc _ref_right16
    ; Keep the high half in A, shifting its outgoing carry into the low half.
    ; 20 B, one scratch byte; count=0:26 cycles; count>0:24+12*count.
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
.endproc
_ref_right16_end:

.align $100
.export _ref_signed_right16, _ref_signed_right16_end
.proc _ref_signed_right16
    ; CMP copies the high byte's sign to carry; ROR reinstates that sign and
    ; passes the low outgoing bit into the other half. Arithmetic signed shift
    ; is this target's documented implementation-defined C behavior.
    ; 22 B, one scratch byte; count=0:26 cycles; count>0:24+14*count.
    lda $20
    sta $40
    lda $21
    ldx $22
    beq done
loop:
    cmp #$80
    ror a
    ror $40
    dex
    bne loop
done:
    tax
    lda $40
    rts
.endproc
_ref_signed_right16_end:

.export _ref_tile_offset, _ref_tile_offset_end
.proc _ref_tile_offset
    ; A 28-column tile-map offset: 28*r+c = ((8*r)-r)*4+c.
    ; With byte inputs the maximum 7395 fits a signed 16-bit intermediate.
    ; Maintain the low half in A and the high half in $40; borrow/carry
    ; connects the halves. 43 B, 82 cycles, one scratch byte.
    lda #0
    sta $40
    lda $20
    .repeat 3
        asl a
        rol $40
    .endrepeat
    sec
    sbc $20
    tay
    lda $40
    sbc #0
    sta $40
    tya
    .repeat 2
        asl a
        rol $40
    .endrepeat
    clc
    adc $21
    tay
    lda $40
    adc #0
    tax
    tya
    rts
.endproc
_ref_tile_offset_end:
