@ A hot loop that rewrites WAITCNT from compiled code every 256 iterations:
@ the store drops all compiled code, including the function making it.
@ Run with --hot 1.
.text
.arm
_start:
  b main
.space 0x1FC
main:
  ldr r0, =0x04000204
  ldr r1, =0x4317
  mov r2, #0
  mov r3, #0
  mov r7, #0
  ldr r4, =0x03000000
loop:
  add r3, r3, #1
  tst r3, #0xFF
  bne skip
  eors r7, r7, #1
  strhne r1, [r0]
  strheq r2, [r0]
  ldrh r5, [r0]
  add r3, r3, r5
skip:
  str r3, [r4]
  ldr r6, [r4]
  add r6, r6, r3
  b loop
.ltorg
