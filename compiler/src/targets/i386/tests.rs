use super::*;

/// Hand-picked instruction encodings exercise both directions. None of the
/// encodings depends on assembler listing comments or an original program.
fn check(pc: u32, bytes: &[u8], source: &str) {
    assert_eq!(decode(bytes, pc), Some((bytes.len(), source.to_owned())));
    assert_eq!(encode(source, pc).unwrap(), bytes);
    for short in 0..bytes.len() {
        assert_eq!(
            decode(&bytes[..short], pc),
            None,
            "cut {source} at byte {short}"
        );
    }
}

#[test]
fn real_mode_memory_and_strings() {
    check(
        0,
        &[0x2e, 0x8b, 0x82, 0x00, 0x01],
        "mov ax, [cs:bp+si+$0100]",
    );
    check(0, &[0x89, 0x46, 0x00], "mov [bp], ax");
    check(0, &[0x89, 0x5d, 0x80], "mov [di-$80], bx");
    check(
        0,
        &[0x36, 0xc7, 0x07, 0xaa, 0x55],
        "mov word [ss:bx], $55aa",
    );
    check(0, &[0x8e, 0xd8], "mov ds, ax");
    check(0, &[0x8c, 0x0c], "mov [si], cs");
    check(0, &[0xfc], "cld");
    check(0, &[0xf3, 0xa5], "rep movsw");
    check(0, &[0xf2, 0xae], "repne scasb");
    check(0, &[0xcd, 0x21], "int $21");
    check(0, &[0x9c], "pushf");
    check(0, &[0x90], "nop");
    check(0, &[0x83, 0xc5, 0xff], "add bp, byte -$01");
    check(0, &[0xd3, 0xe3], "shl bx, cl");
    check(0, &[0xd1, 0xe3], "shl bx, 1");
    check(0, &[0xc1, 0xe3, 1], "shl bx, $01");
    check(0, &[0x6b, 0xc1, 0x80], "imul ax, cx, byte -$80");
    check(0, &[0xf0, 0x01, 0x0f], "lock add [bx], cx");
}

#[test]
fn independent_386_overrides_and_two_byte_instructions() {
    check(0, &[0x66, 0x8b, 0x07], "mov eax, [bx]");
    check(0, &[0x66, 0x8c, 0xe2], "mov edx, fs");
    check(0, &[0x66, 0x0f, 0x02, 0xc3], "lar eax, bx");
    check(0, &[0x66, 0x0f, 0x03, 0xca], "lsl ecx, dx");
    check(0, &[0x67, 0x8b, 0x07], "mov ax, [edi]");
    check(
        0,
        &[0x64, 0x67, 0x66, 0x8b, 0x44, 0x8b, 0xfc],
        "mov eax, [fs:ebx+ecx*4-$04]",
    );
    check(
        0,
        &[0x67, 0x03, 0x04, 0xdd, 0x34, 0x12, 0x00, 0x00],
        "add ax, [ebx*8+$00001234]",
    );
    check(
        0,
        &[0x67, 0xa1, 0x34, 0x12, 0x00, 0x00],
        "a32 mov ax, [$00001234]",
    );
    check(
        0,
        &[0x66, 0x0f, 0xbe, 0x4f, 0x03],
        "movsx ecx, byte [bx+$03]",
    );
    check(0, &[0x66, 0x0f, 0xb7, 0xd3], "movzx edx, bx");
    check(0, &[0x0f, 0xaf, 0xd1], "imul dx, cx");
    check(0, &[0x66, 0x0f, 0xa4, 0xca, 0x07], "shld edx, ecx, $07");
    check(0, &[0x0f, 0x95, 0xc0], "setne al");
    check(0, &[0x66, 0xf3, 0xa5], "rep movsd");
    check(0, &[0x0f, 0xa0], "push fs");
    check(0, &[0x66, 0x60], "pushad");
    check(0, &[0x66, 0x99], "cdq");
}

#[test]
fn preserve_instruction_choices() {
    check(0, &[0x8b, 0xc3], "mov.ld ax, bx");
    check(0, &[0x89, 0xd8], "mov ax, bx");
    check(0, &[0xff, 0xc3], "inc.rm bx");
    check(0, &[0x43], "inc bx");
    check(0, &[0xa1, 0x00, 0x12], "mov ax, [$1200]");
    check(0, &[0x8b, 0x06, 0x00, 0x12], "mov ax, [word $1200]");
    check(0, &[0x8b, 0x87, 0x04, 0], "mov ax, [word bx+$0004]");
    check(0, &[0x8b, 0x47, 0], "mov ax, [byte bx]");
    check(0, &[0x81, 0xf8, 0x0f, 0x00], "cmp.rm ax, $000f");
    check(0, &[0x3d, 0x0f, 0x00], "cmp ax, $000f");
}

#[test]
fn jumps_keep_width_and_far_segment() {
    check(0x18000, &[0x75, 0x80], "jne short $017f82");
    check(0x0100, &[0xeb, 0x7f], "jmp short $000181");
    check(0x0100, &[0xe9, 0x01, 0x00], "jmp near $000104");
    check(0x0100, &[0xe8, 0xfd, 0xff], "call $000100");
    check(0x20000, &[0x0f, 0x84, 0x00, 0x80], "je near $018004");
    check(0x100, &[0x67, 0xe3, 0x00], "jecxz $000103");
    check(
        0x120000,
        &[0x66, 0x0f, 0x8c, 0x05, 0x00, 0xfe, 0xff],
        "jl near dword $10000c",
    );
    check(0, &[0x9a, 0x78, 0x56, 0x34, 0x12], "call $1234:$5678");
    check(0, &[0xea, 0x00, 0x80, 0x20, 0x01], "jmp $0120:$8000");
    check(0, &[0xff, 0x1f], "call far word [bx]");
    check(0, &[0xff, 0xd3], "call bx");
    check(0, &[0xca, 0x08, 0], "retf $0008");
}

#[test]
fn rejects_bad_operands_ranges_and_reserved_encodings() {
    for input in [
        "jmp short $000182",
        "jne short $000081",
        "call $ff0000",
        "mov cx,al",
        "mov cs,ax",
        "mov ax,[ax]",
        "mov bx,[di+si]",
        "inc [bx]",
        "mov cx,[ecx+esp*4]",
        "mov [bx+ebx],ax",
        "mov dx,[bp+si+1+]",
        "mov al,256",
        "mov ax,$10000",
        "pop cs",
        "lea di,dx",
        "jmp far dx",
        "lock inc ax",
        "lock cmp [bx],ax",
        "mov [si],[di]",
        "ret 1,2",
        "push byte 256",
        "mov eax,[esp+eax*3]",
        "mov ss,cs",
        "call far $10000:$1234",
        "nop bx",
    ] {
        assert!(encode(input, 0x100).is_err(), "accepted {input}");
    }
    for data in [
        &[0x8e, 0xc8][..],
        &[0xff, 0xd8],
        &[0x8d, 0xc0],
        &[0xff, 0xf8],
        &[0xf0, 0x41],
        &[0x66; 16],
    ] {
        assert_eq!(decode(data, 0), None);
    }
}

#[test]
fn every_modrm_byte_in_default_and_extended_register_widths() {
    for opcode in [0x01, 0x03, 0x8b, 0x83, 0xf7, 0xff] {
        for mod_rm in 0..=u8::MAX {
            for prefix in [&[][..], &[0x66], &[0x67], &[0x67, 0x66]] {
                let mut input = prefix.to_vec();
                input.extend([
                    opcode, mod_rm, 0x54, 0x0f, 0xfc, 0x80, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06,
                    0x07,
                ]);
                if let Some((len, text)) = decode(&input, 0x3ff0) {
                    assert_eq!(encode(&text, 0x3ff0).unwrap(), input[..len], "{text}");
                } else {
                    let ext = (mod_rm >> 3) & 7;
                    let reserved = opcode == 0xf7 && ext == 1
                        || opcode == 0xff && (ext == 7 || mod_rm >= 0xc0 && matches!(ext, 3 | 5));
                    assert!(reserved, "unsupported {input:02x?}");
                }
            }
        }
    }
}
