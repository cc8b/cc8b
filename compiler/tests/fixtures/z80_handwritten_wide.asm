hand_add16:
    ld hl,(z_word__arg0)
    ld de,(z_word__arg1)
    add hl,de
    ld (z_word__result),hl
    ret
hand_add16_end:
hand_sub16:
    ld hl,(z_word__arg0)
    ld de,(z_word__arg1)
    or a
    sbc hl,de
    ld (z_word__result),hl
    ret
hand_sub16_end:
hand_bcd16:
    ld hl,z_word__arg0
    ld de,z_word__arg1
    or a
    ld a,(de)
    ld b,a
    ld a,(hl)
    adc a,b
    daa
    ld (z_word__result),a
    inc hl
    inc de
    ld a,(de)
    ld b,a
    ld a,(hl)
    adc a,b
    daa
    ld (z_word__result+1),a
    ret
hand_bcd16_end:
hand_add32:
    ld hl,z_dword__arg0
    ld de,z_dword__arg1
    or a
    ld a,(de)
    ld b,a
    ld a,(hl)
    adc a,b
    ld (z_dword__result),a
    inc hl
    inc de
    ld a,(de)
    ld b,a
    ld a,(hl)
    adc a,b
    ld (z_dword__result+1),a
    inc hl
    inc de
    ld a,(de)
    ld b,a
    ld a,(hl)
    adc a,b
    ld (z_dword__result+2),a
    inc hl
    inc de
    ld a,(de)
    ld b,a
    ld a,(hl)
    adc a,b
    ld (z_dword__result+3),a
    ret
hand_add32_end:
hand_bcd32:
    ld hl,z_dword__arg0
    ld de,z_dword__arg1
    or a
    ld a,(de)
    ld b,a
    ld a,(hl)
    adc a,b
    daa
    ld (z_dword__result),a
    inc hl
    inc de
    ld a,(de)
    ld b,a
    ld a,(hl)
    adc a,b
    daa
    ld (z_dword__result+1),a
    inc hl
    inc de
    ld a,(de)
    ld b,a
    ld a,(hl)
    adc a,b
    daa
    ld (z_dword__result+2),a
    inc hl
    inc de
    ld a,(de)
    ld b,a
    ld a,(hl)
    adc a,b
    daa
    ld (z_dword__result+3),a
    ret
hand_bcd32_end:
