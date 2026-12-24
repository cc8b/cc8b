; Independent references. Ordinary reloads disappear; every store, unknown
; observation, volatile access and required N/Z definition remains in place.
.macro enter_case
    lda $9102
    pha
    plp
.endmacro
.macro leave_case
    php
    sta $9110
    pla
    sta $9111
    cld
    rts
.endmacro
.export hand_repeat,hand_repeat_end
hand_repeat:
    enter_case
    lda __eb_obj_data
    sta __eb_frames+8
    tax
    leave_case
hand_repeat_end:
.export hand_store,hand_store_end
hand_store:
    enter_case
    lda $9100
    sta __eb_obj_data
    leave_case
hand_store_end:
.export hand_flags_live,hand_flags_live_end
hand_flags_live:
    enter_case
    lda __eb_obj_data
    ldx #0
    lda __eb_obj_data
    leave_case
hand_flags_live_end:
.export hand_flags_dead,hand_flags_dead_end
hand_flags_dead:
    enter_case
    lda __eb_obj_data
    ldx #0
    cmp #7
    leave_case
hand_flags_dead_end:
.export hand_volatile_read,hand_volatile_read_end
hand_volatile_read:
    enter_case
    lda $9100
    sta __eb_obj_data
    lda __eb_obj_data
    leave_case
hand_volatile_read_end:
.export hand_volatile_store,hand_volatile_store_end
hand_volatile_store:
    enter_case
    lda __eb_obj_data
    sta __eb_obj_data
    lda __eb_obj_data
    leave_case
hand_volatile_store_end:
.export hand_alias,hand_alias_end
hand_alias:
    enter_case
    ldx $9101
    lda __eb_obj_data
    stx $9000
    lda __eb_obj_data
    leave_case
hand_alias_end:
.export hand_readonly,hand_readonly_end
hand_readonly:
    enter_case
    lda $9100
    sta __eb_obj_rom
    lda __eb_obj_rom
    leave_case
hand_readonly_end:
.export hand_bounds,hand_bounds_end
hand_bounds:
    enter_case
    lda __eb_obj_data+16
    lda __eb_obj_data+16
    leave_case
hand_bounds_end:
.export hand_join,hand_join_end
hand_join:
    enter_case
    lda __eb_obj_data
    bmi @join
    nop
@join:
    leave_case
hand_join_end:
.export hand_indexed,hand_indexed_end
hand_indexed:
    enter_case
    lda $9101
    and #15
    tay
    lda $9100
    sta __eb_obj_data,y
    bpl @join
    nop
@join:
    leave_case
hand_indexed_end:
.export hand_changed,hand_changed_end
hand_changed:
    enter_case
    lda $9101
    and #1
    tax
    lda __eb_obj_data,x
    bmi @join
    inx
@join:
    lda __eb_obj_data,x
    leave_case
hand_changed_end:
.export hand_loop,hand_loop_end
hand_loop:
    enter_case
    ldx #3
@loop:
    lda __eb_obj_data
    sta __eb_frames+8
    sta $9104
    dex
    bne @loop
    leave_case
hand_loop_end:
.export hand_decimal,hand_decimal_end
hand_decimal:
    enter_case
    sed
    lda $9100
    ldx #0
    sta __eb_obj_data
    lda __eb_obj_data
    leave_case
hand_decimal_end:
.export hand_call,hand_call_end
hand_call:
    enter_case
    lda __eb_obj_data
    jsr change_global
    lda __eb_obj_data
    leave_case
hand_call_end:
