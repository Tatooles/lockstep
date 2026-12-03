@ ARM7 half of xcpu.s: calls a routine in main RAM (0x02003000) that the
@ ARM9 rewrites, and rewrites the ARM9's routine (0x02002000).
        .arm
        .text
start:
        ldr r1, =0x02003000
        adr r2, rout
        ldmia r2, {r5, r6, r10, r11}
        stmia r1, {r5, r6, r10, r11}
        ldr r7, =0x02180000             @ log
        ldr r4, =0x02002008             @ the ARM9 routine's mov r0, #imm
        ldr r3, =0xE3A00000             @ mov r0, #0
        mov r8, #0
        mov r9, #0
loop:
        ldr r1, =0x02003000
        mov lr, pc
        bx r1
        and r2, r8, #0xFF
        str r0, [r7, r2, lsl #2]
        add r9, r9, r0
        str r9, [r7, #0x400]
        add r8, r8, #1
        tst r8, #0x1F                   @ every 32 calls, patch the ARM9's
        andeq r2, r8, #0xFF00
        orreq r2, r3, r2, lsr #8
        streq r2, [r4]
        b loop

rout:
        mov r1, #0
        mov r2, #0
        mov r0, #3
        bx lr
        .ltorg
