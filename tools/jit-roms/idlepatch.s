@ A Thumb wait loop in IWRAM that the interpreter judges idle (pure), then
@ rewritten to contain a store: the interpreter keeps its cached verdict for
@ that branch, so compiled code must too. The driver is ARM, which has no
@ idle check, so nothing else replaces the cached branch. Run with --hot 1.
.syntax unified
.text
.arm
_start:
  b main
.space 0x1FC
main:
  adr r0, tloop
  ldr r1, =0x03000100
  ldmia r0, {r4-r7}
  stmia r1, {r4-r7}
  ldr r1, =0x04000006
  ldr r3, =0x03000200
  ldr r9, =0x03000101
  mov r2, #100
  mov lr, pc
  bx r9
  @ The nop becomes strh r0, [r3].
  ldr r4, =0x8018
  ldr r5, =0x03000102
  strh r4, [r5]
frame:
  mov r2, #50
  mov lr, pc
  bx r9
  mov r2, #150
  mov lr, pc
  bx r9
  b frame
.ltorg
.thumb
.align 2
@ Wait until VCOUNT equals r2.
tloop:
  ldrh r0, [r1]
  mov r8, r8
  cmp r0, r2
  bne tloop
  bx lr
  nop
  nop
  nop
