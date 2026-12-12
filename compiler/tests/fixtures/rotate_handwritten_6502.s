; Independent rotate-left-one references. Same static memory-result ABI;
; decimal mode is clear and carry has no caller-visible return contract.
.segment "CODE"
.ifdef rotate32__arg0
.export hand_rotate32, hand_rotate32_end
hand_rotate32:
    lda rotate32__arg0+3
    asl a
    lda rotate32__arg0
    rol a
    sta rotate32__result
    lda rotate32__arg0+1
    rol a
    sta rotate32__result+1
    lda rotate32__arg0+2
    rol a
    sta rotate32__result+2
    lda rotate32__arg0+3
    rol a
    sta rotate32__result+3
    rts
hand_rotate32_end:
.endif

.ifdef __eb_obj_pattern
.export hand_rotate_global, hand_rotate_global_end, test_global_pattern
test_global_pattern = __eb_obj_pattern
hand_rotate_global:
    lda __eb_obj_pattern+3
    asl a
    rol __eb_obj_pattern
    rol __eb_obj_pattern+1
    rol __eb_obj_pattern+2
    rol __eb_obj_pattern+3
    lda #0
    rol a
    sta rotate_global__result
    rts
hand_rotate_global_end:
.endif
