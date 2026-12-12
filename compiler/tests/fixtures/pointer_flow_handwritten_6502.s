; Independent routines retain one address while ordinary reads leave the
; pointer and its backing bytes unchanged. Every actual user access remains.
.export hand_diamond,hand_diamond_end
hand_diamond:
    fixture_prefix
    fixture_setup
    ldy #0
    lda (__eb_src),y
    sta __eb_obj_data+8
    lda fixture__arg1
    beq @left
    eor #31
    jmp @join
@left:
    eor #63
@join:
    lda (__eb_src),y
    sta __eb_obj_data+9
    fixture_suffix
hand_diamond_end:

.export hand_loop,hand_loop_end
hand_loop:
    fixture_prefix
    fixture_setup
    lda fixture__arg1
    and #15
    ora #1
    tax
    ldy #0
@loop:
    lda (__eb_src),y
    sta __eb_obj_data+8
    iny
    dex
    bne @loop
    fixture_suffix
hand_loop_end:

.export hand_flags,hand_flags_end
hand_flags:
    fixture_prefix
    fixture_setup
    lda fixture__arg1
    beq @join
    eor #31
@join:
    lda fixture__arg0+1
    php
    pla
    sta __eb_obj_data+8
    ldy #0
    lda (__eb_src),y
    fixture_suffix
hand_flags_end:

.export hand_alias,hand_alias_end
hand_alias:
    fixture_prefix
    fixture_setup
    lda fixture__arg1
    beq @join
    inc fixture__value0
@join:
    lda fixture__arg0
    sta __eb_src
    ldy #0
    lda (__eb_src),y
    fixture_suffix
hand_alias_end:

; Arbitrary stores and calls may replace reserved pointer bytes. Both halves
; must be established again even when the C pointer's backing RAM is unchanged.
.export hand_unknown,hand_unknown_end
hand_unknown:
    fixture_prefix
    fixture_setup
    lda #<(__eb_src)
    sta __eb_dst
    lda #>(__eb_src)
    sta __eb_dst+1
    ldy #0
    lda fixture__arg1
    sta (__eb_dst),y
@join:
    fixture_setup
    lda (__eb_src),y
    fixture_suffix
hand_unknown_end:

.export hand_call,hand_call_end
hand_call:
    fixture_prefix
    fixture_setup
    jsr pointer_clobber
@join:
    fixture_setup
    ldy #0
    lda (__eb_src),y
    fixture_suffix
hand_call_end:

.export hand_global,hand_global_end
hand_global:
    fixture_prefix
    fixture_setup
    lda #<(__eb_obj_data+32)
    sta __eb_dst
    lda #>(__eb_obj_data+32)
    sta __eb_dst+1
    ldy #0
    lda fixture__arg1
    sta (__eb_dst),y
@join:
    lda (__eb_src),y
    fixture_suffix
hand_global_end:
