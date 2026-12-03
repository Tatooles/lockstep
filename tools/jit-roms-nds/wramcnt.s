@ ARM9: the same address in shared WRAM (0x03000000) holds different code
@ depending on WRAMCNT. Calls it while flipping WRAMCNT, so compiled code
@ for one bank must not run once the other is mapped. The two routines start
@ with the same two instructions, so the prefetch check alone can't tell
@ them apart.
        .arm
        .text
start:
        ldr r0, =0x0B00000A             @ move DTCM (16 KB) out of the way
        mcr p15, 0, r0, c9, c1, 0
        ldr r4, =0x04000247             @ WRAMCNT
        mov r0, #0                      @ ARM9 gets all 32 KB
        strb r0, [r4]
        ldr r1, =0x03000000
        adr r2, rout_a
        ldmia r2, {r5, r6, r10, r11}
        stmia r1, {r5, r6, r10, r11}
        ldr r1, =0x03004000
        adr r2, rout_b
        ldmia r2, {r5, r6, r10, r11}
        stmia r1, {r5, r6, r10, r11}
        ldr r7, =0x02100000             @ log
        mov r8, #0
        mov r9, #0
loop:
        mov r0, r8, lsr #6              @ WRAMCNT 0 (bank A) or 1 (bank B)
        and r0, r0, #1
        strb r0, [r4]
        ldr r1, =0x03000000
        blx r1
        and r2, r8, #0xFF
        str r0, [r7, r2, lsl #2]
        add r9, r9, r0
        str r9, [r7, #0x400]
        add r8, r8, #1
        b loop

rout_a:
        mov r1, #0
        mov r2, #0
        mov r0, #1
        bx lr
rout_b:
        mov r1, #0
        mov r2, #0
        mov r0, #2
        bx lr
        .ltorg
