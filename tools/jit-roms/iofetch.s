@ Branches into I/O and runs it as Thumb code: at 0x04000100 the opcode is
@ timer 0's counter, which counts every cycle, so the fetch must happen at
@ the interpreter's cycle. The timer restarts just before, so the counter is
@ small: movs rX, rY with registers that depend on the cycle. Timer 0's
@ control (0x0080, lsls r0, r0, #2) and timer 1's frozen counter (0x4770,
@ bx lr) follow. Run with --hot 1.
.syntax unified
.text
.arm
_start:
  b main
.space 0x1FC
main:
  ldr r1, =0x04000100
  @ Timer 1: load 0x4770 into its counter, then stop it.
  ldr r2, =0x00834770
  str r2, [r1, #4]
  mov r2, #0
  strh r2, [r1, #6]
  mov r8, #0
  mov r9, #0x80
loop:
  @ Restart timer 0 at one tick per cycle.
  mov r2, #0
  strh r2, [r1, #2]
  strh r9, [r1, #2]
  ldr r0, =0x04000101
  mov lr, pc
  bx r0
  @ Keep what the counter's opcode did.
  add r8, r8, r0
  add r8, r8, r1
  add r8, r8, r2
  add r8, r8, r3
  add r8, r8, r4
  add r8, r8, r5
  add r8, r8, r6
  add r8, r8, r7
  ldr r1, =0x04000100
  b loop
.ltorg
