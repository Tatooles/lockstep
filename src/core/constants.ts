export const SCREEN_W = 160;
export const SCREEN_H = 144;
/** T-cycles per frame. */
export const CYCLES_PER_FRAME = 70224;
/** CPU clock in T-cycles per second. */
export const CLOCK_HZ = 4194304;
export const FRAME_RATE = CLOCK_HZ / CYCLES_PER_FRAME; // ~59.7275

export const Button = {
  Right: 0,
  Left: 1,
  Up: 2,
  Down: 3,
  A: 4,
  B: 5,
  Select: 6,
  Start: 7,
} as const;
/** GBA shoulder buttons, numbered after the Game Boy's eight. */
export const Shoulder = { L: 8, R: 9 } as const;
/** DS X and Y buttons, numbered after L and R. */
export const Face = { X: 10, Y: 11 } as const;

export type ButtonId = (typeof Button)[keyof typeof Button];
export type ButtonName = keyof typeof Button;
