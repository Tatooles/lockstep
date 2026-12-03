@ BX to 0x02FFFFFC, the last word of EWRAM's mirror: the refill fetches one
@ word from EWRAM and the next from IWRAM, at different costs. Run with --hot 1.
.text
.arm
_start:
  b main
.space 0x1FC
main:
  ldr r0, =0x0203FFFC
  ldr r1, =0xE2899001      @ add r9, r9, #1
  str r1, [r0]
  ldr r0, =0x03000000
  ldr r1, =0xE12FFF1E      @ bx lr
  str r1, [r0]
  ldr r11, =0x02FFFFFC
  mov r9, #0
loop:
  mov lr, pc
  bx r11
  add r8, r8, #1
  b loop
.ltorg
