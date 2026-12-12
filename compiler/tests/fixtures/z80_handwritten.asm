; Independent Z80 references. The Rust harness supplies argument/result EQU
; addresses from the generated image; none of these bodies comes from cc8b.
hand_add8:
    ld a,(z_add8__arg0)
    ld b,a
    ld a,(z_add8__arg1)
    add a,b
    ld (z_add8__result),a
    ret
hand_add8_end:
hand_sub8:
    ld a,(z_sub8__arg1)
    ld b,a
    ld a,(z_sub8__arg0)
    sub b
    ld (z_sub8__result),a
    ret
hand_sub8_end:
hand_logic8:
    ld a,(z_logic8__arg0)
    ld b,a
    ld a,(z_logic8__arg1)
    xor b
    ld (z_logic8__result),a
    ret
hand_logic8_end:
hand_bcd8:
    ld a,(z_bcd8__arg0)
    ld b,a
    ld a,(z_bcd8__arg1)
    add a,b
    daa
    ld (z_bcd8__result),a
    ret
hand_bcd8_end:
hand_product8:
    ld a,(z_product8__arg0)
    ld e,a
    ld d,0
    ld a,(z_product8__arg1)
    ld hl,0
    ld b,8
hand_product8_loop:
    srl a
    jr nc,hand_product8_no_add
    add hl,de
hand_product8_no_add:
    sla e
    rl d
    djnz hand_product8_loop
    ld (z_product8__result),hl
    ret
hand_product8_end:
