@ Code in IWRAM whose first instruction overwrites the next one, which is
@ also a block start: the interpreter runs the prefetched (old) opcode.
@ Run with --hot 1.
.text
.arm
_start:
  b main
.space 0x1FC
main:
  @ copy routine to IWRAM 0x03000100
  adr r0, routine
  ldr r1, =0x03000100
  adr r2, routine_end
copy:
  ldr r3, [r0], #4
  str r3, [r1], #4
  cmp r0, r2
  blo copy
  ldr r8, =0x03000104      @ address of patch in IWRAM
  ldr r11, =0x03000100
  mov r9, #0
  ldr r5, =0xE2899001      @ add r9, r9, #1
  ldr r6, =0xE2899002      @ add r9, r9, #2
outer:
  mov r7, r5
  tst r9, #1
  movne r7, r6
  mov r10, #3
  mov lr, pc
  bx r11
  ldr r4, =0x03000000
  str r9, [r4]
  b outer
.ltorg
.align 2
routine:
  str r7, [r8]
patch:
  add r9, r9, #1
  subs r10, r10, #1
  bne patch
  bx lr
routine_end:
