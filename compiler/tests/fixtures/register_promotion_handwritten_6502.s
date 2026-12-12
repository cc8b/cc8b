; Independent native memory-ABI references. Count/value live in X/Y; no extra
; scratch, zero page, undocumented opcodes or word-sized arithmetic are used.
.segment "CODE"
.export hand_promotion_up, hand_promotion_up_end
.export hand_promotion_down, hand_promotion_down_end
.export hand_promotion_wrap_up, hand_promotion_wrap_up_end
.export hand_promotion_wrap_down, hand_promotion_wrap_down_end

hand_promotion_up:
    ldx promotion_up__arg0
    ldy promotion_up__arg1
    beq up_done
up_loop:
    inx
    dey
    bne up_loop
up_done:
    txa
    eor #$5a
    sta promotion_up__result
    rts
hand_promotion_up_end:

hand_promotion_down:
    ldx promotion_down__arg0
    ldy promotion_down__arg1
    beq down_done
down_loop:
    dex
    dey
    bne down_loop
down_done:
    txa
    eor #$a5
    sta promotion_down__result
    rts
hand_promotion_down_end:

hand_promotion_wrap_up:
    ldx promotion_wrap_up__arg0
wrap_up_loop:
    inx
    cpx promotion_wrap_up__arg1
    bne wrap_up_loop
    txa
    eor #$5a
    sta promotion_wrap_up__result
    rts
hand_promotion_wrap_up_end:

hand_promotion_wrap_down:
    ldx promotion_wrap_down__arg0
wrap_down_loop:
    dex
    cpx promotion_wrap_down__arg1
    bne wrap_down_loop
    txa
    eor #$a5
    sta promotion_wrap_down__result
    rts
hand_promotion_wrap_down_end:

; A reference for an opaque call before the promoted loop. Spell the helper's
; conditional behavior here, independently of the compiler's private-call ABI.
.export hand_promotion_after_call, hand_promotion_after_call_end
hand_promotion_after_call:
    lda promotion_after_call__arg0
    lsr a
    lda promotion_after_call__arg0
    bcc @even
    eor #$81
    jmp @ready
@even:
    clc
    adc #3
@ready:
    tax
    ldy promotion_after_call__arg1
    beq @done
@loop:
    inx
    dey
    bne @loop
@done:
    txa
    eor #$5a
    sta promotion_after_call__result
    rts
hand_promotion_after_call_end:

; Exactly one source-pointer read, followed by a pure countdown loop. Pointer
; staging uses the compiler's existing zero-page reservation, not extra scratch.
.export hand_promotion_after_read, hand_promotion_after_read_end
hand_promotion_after_read:
    lda promotion_after_read__arg0
    sta __eb_src
    lda promotion_after_read__arg0+1
    sta __eb_src+1
    ldy #0
    lda (__eb_src),y
    tax
    ldy promotion_after_read__arg1
    beq @done
@loop:
    dex
    dey
    bne @loop
@done:
    txa
    eor #$a5
    sta promotion_after_read__result
    rts
hand_promotion_after_read_end:
