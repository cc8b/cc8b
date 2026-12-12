; Same static byte-argument/byte-result ABI. No flags returned to the caller.
.segment "CODE"
.export hand_byte_promoted, hand_byte_promoted_end
hand_byte_promoted:
    lda byte_promoted__arg0
    asl a
    sta byte_promoted__result
    rts
hand_byte_promoted_end:
