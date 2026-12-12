; Independent constant sixteen-byte copy using the same ordinary global
; objects and existing pointer ABI. The loop retains Y=0 and full pointer
; increments, including page/16-bit wrapping; it does not use hidden scratch.
.segment "CODE"
.align 256
.export hand_copy_fixed, hand_copy_fixed_end, hand_copy_loop, hand_copy_loop_end
hand_copy_fixed:
    lda #<(profiles+16)
    sta __eb_src
    lda #>(profiles+16)
    sta __eb_src+1
    lda #<output
    sta __eb_dst
    lda #>output
    sta __eb_dst+1
    ldx #16
    jsr hand_copy_loop
    rts
hand_copy_fixed_end:
hand_copy_loop:
    ldy #0
loop:
    lda (__eb_src),y
    sta (__eb_dst),y
    inc __eb_src
    bne source_ready
    inc __eb_src+1
source_ready:
    inc __eb_dst
    bne destination_ready
    inc __eb_dst+1
destination_ready:
    dex
    bne loop
    rts
hand_copy_loop_end:
