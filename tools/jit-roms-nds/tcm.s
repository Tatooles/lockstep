@ ARM9 and its tightly coupled memories.
@ - Routine A lives in main RAM at 0x02004000 and is patched every 32
@   calls. Every 64 calls, just before a patch, DTCM moves onto it or away
@   (CP15 writes). DTCM is data-only: while it's there, the patches land in
@   DTCM, the CPU still runs main RAM's code, and a load from the routine
@   reads DTCM.
@ - Routine B lives in ITCM at 0x1000 and is patched every 32 calls.
@ The routines start with the same two instructions, so the prefetch check
@ alone can't tell versions apart.
        .arm
        .text
start:
        ldr r0, =0x0B00000A             @ DTCM (16 KB) out of the way
        mcr p15, 0, r0, c9, c1, 0
        ldr r1, =0x02004000
        adr r2, rout
        ldmia r2, {r3, r5, r6, r10}
        stmia r1, {r3, r5, r6, r10}
        mov r1, #0x1000
        stmia r1, {r3, r5, r6, r10}
        ldr r7, =0x02100000             @ log
        mov r8, #0
        mov r9, #0
loop:
        tst r8, #0x1F
        bne call
        tst r8, #0x20
        bne patch
        tst r8, #0x40                   @ DTCM onto the routine, or away
        ldreq r0, =0x0B00000A
        ldrne r0, =0x0200400A
        mcr p15, 0, r0, c9, c1, 0
patch:
        mov r2, r8, lsr #5              @ mov r0, #(r8 >> 5) & 0xFF
        and r2, r2, #0xFF
        ldr r0, =0xE3A00000
        orr r0, r0, r2
        ldr r1, =0x02004008             @ main RAM, or DTCM when it's there
        str r0, [r1]
        add r0, r0, #0x80
        ldr r1, =0x1008                 @ the ITCM routine
        str r0, [r1]
call:
        ldr r1, =0x02004000
        blx r1
        add r9, r9, r0
        mov r1, #0x1000
        blx r1
        add r9, r9, r0, lsl #8
        ldr r0, =0x02004008             @ data side: DTCM when it's there
        ldr r0, [r0]
        add r9, r9, r0
        and r2, r8, #0xFF
        str r9, [r7, r2, lsl #2]
        add r8, r8, #1
        b loop

rout:
        mov r1, #0
        mov r2, #0
        mov r0, #1
        bx lr
        .ltorg
