@ A plain ROM loop. With --hook 8000208 the hook at its head must stop
@ the JIT core exactly as often as the interpreter. Run with --hot 1.
.text
.arm
_start:
  b main
.space 0x1FC
main:
  mov r3, #0
  ldr r4, =0x03000000
loop:
  add r3, r3, #1
  tst r3, #0xFF
  bne skip
  add r3, r3, #5
skip:
  str r3, [r4]
  ldr r6, [r4]
  b loop
.ltorg
