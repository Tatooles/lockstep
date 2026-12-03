@ A Thumb loop of 200 compare-and-branch steps: more blocks than one region
@ holds, so the translator has to take less of it. Run with --hot 1.
.syntax unified
.text
.arm
_start:
  b main
.space 0x1FC
main:
  adr r0, tcode+1
  bx r0
.thumb
.align 2
tcode:
  movs r1, #0
  movs r2, #0
  movs r4, #3
  lsls r4, r4, #24
loop:
  adds r2, #1
  lsls r2, r2, #24
  lsrs r2, r2, #24
.set i, 0
.rept 200
  cmp r2, #(i & 0xFF)
  beq 1f
  adds r1, #1
1:
.set i, i + 1
.endr
  str r1, [r4]
  b loop
