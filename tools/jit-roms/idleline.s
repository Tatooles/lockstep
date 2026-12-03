@ A Thumb wait loop in IWRAM whose first instruction is alone at the end of
@ a 64-byte code line (and hooked, so never compiled): the compiled branch
@ on the next line bakes in its verdict that the loop isn't idle, so a
@ store that makes the loop idle must drop it. Between runs another short
@ loop makes the interpreter judge this one again. Run with --hot 1 and
@ --hook 300003E.
.syntax unified
.text
.arm
_start:
  b main
.space 0x1FC
main:
  adr r0, tsrc
  ldr r1, =0x0300003C
  ldmia r0, {r4-r7}
  stmia r1, {r4-r7}
  ldr r1, =0x04000006
  ldr r3, =0x03000200
  ldr r9, =0x0300003F
  adr r11, other+1
  ldr r12, =0x0300003E
  mov r10, #0
frame:
  mov r2, #100
  mov lr, pc
  bx r9
  mov lr, pc
  bx r11
  @ Flip the loop's first instruction: nop (idle) or a store (not idle).
  eors r10, r10, #1
  ldrne r4, =0x46C0
  ldreq r4, =0x6018
  strh r4, [r12]
  mov r2, #50
  mov lr, pc
  bx r9
  b frame
.ltorg
.thumb
.align 2
@ Copied to 0x0300003C: the loop starts at 0x0300003E, its branch is at
@ 0x03000044. Waits until VCOUNT equals r2.
tsrc:
  nop
tloop:
  str r0, [r3]
  ldrh r0, [r1]
  cmp r0, r2
  bne tloop
  bx lr
  nop
  nop
@ Another short loop, so the interpreter's cached idle branch changes.
other:
  movs r4, #3
1:
  subs r4, #1
  bne 1b
  bx lr
