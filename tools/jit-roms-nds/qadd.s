@ ARM9: the ARMv5TE saturating and DSP instructions over values near the
@ limits, with the sticky Q flag read back and cleared now and then.
        .arm
        .text
start:
        ldr r7, =0x02100000             @ results
        mov r8, #0
        mov r9, #0
loop:
        adr r6, vals
        and r0, r8, #7
        ldr r4, [r6, r0, lsl #2]
        mov r0, r8, lsr #3
        and r0, r0, #7
        ldr r5, [r6, r0, lsl #2]
        qadd r0, r4, r5
        add r9, r9, r0
        qsub r0, r4, r5
        eor r9, r9, r0
        qdadd r0, r4, r5
        add r9, r9, r0, ror #3
        qdsub r0, r4, r5
        eor r9, r9, r0
        smulbt r0, r4, r5
        add r9, r9, r0
        smlatb r0, r4, r5, r9
        add r9, r9, r0
        smlawb r0, r4, r5, r9
        eor r9, r9, r0
        smlalbb r9, r10, r4, r5
        clz r0, r4
        add r9, r9, r0
        mrs r0, cpsr
        and r2, r8, #0xFF
        str r0, [r7, r2, lsl #2]
        str r9, [r7, #0x400]
        str r10, [r7, #0x404]
        tst r8, #0xF                    @ clear Q every 16 rounds
        biceq r0, r0, #0x08000000
        msreq cpsr_f, r0
        add r8, r8, #1
        b loop

vals:
        .word 0x7FFFFFFF, 0x80000000, 0x40000000, 0xC0000000
        .word 1, 0xFFFFFFFF, 0x00007FFF, 0x12345678
        .ltorg
