; Independent memory-ABI references. The value remains in A through the join
; or loop; no extra zero page or undocumented opcodes are available.
.segment "CODE"
.export hand_flow_join, hand_flow_join_end, hand_flow_loop, hand_flow_loop_end
hand_flow_join:
    lda flow_join__arg0
    cmp flow_join__arg1
    bcc choose_constant
    lda flow_join__arg1
    jmp joined
choose_constant:
    lda #$99
joined:
    eor #$80
    sta flow_join__result
    rts
hand_flow_join_end:

hand_flow_loop:
    ldx flow_loop__arg1
    lda flow_loop__arg0
    cpx #0
    beq finished
repeat:
    eor #$81
    dex
    bne repeat
finished:
    sta flow_loop__result
    rts
hand_flow_loop_end:
