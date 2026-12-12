; Independent nested-call oracle. Its private helper uses A for value/result
; and D for salt; PUSH AF preserves the first result across the second call.
hand_nested:
    ld a,(z_hand_nested__arg1)
    ld d,a
    ld a,(z_hand_nested__arg0)
    call hand_private_byte
    push af
    ld a,(z_hand_nested__arg0)
    ld d,a
    ld a,(z_hand_nested__arg1)
    call hand_private_byte
    ld l,a
    pop af
    ld h,a
    ld (z_hand_nested__result),hl
    ret
hand_private_byte:
    bit 0,a
    jr z,hand_private_even
    xor d
    add a,3
    ret
hand_private_even:
    add a,d
    xor 0x55
    ret
