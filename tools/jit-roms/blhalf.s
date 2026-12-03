@ A Thumb BL whose second half is also entered on its own (as after an
@ interrupt between the halves), in a region that reaches the first half.
@ Run with --hot 1.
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
  movs r5, #0
  movs r7, #0
loop:
  adds r5, #1
  lsls r6, r5, #29
  beq jump
bl_site:
  bl func
  b loop
func:
  adds r7, #1
  bx lr
@ Every 8th time: set LR as the first half would, and jump to the second.
jump:
  mov r0, pc
  subs r0, #11          @ jump + 4 - 11 = bl_site + 3: the second half, Thumb
  adds r1, r0, #1
  mov lr, r1
  bx r0
.if jump - bl_site != 10
.error "bl_site moved"
.endif
