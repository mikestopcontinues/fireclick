// Blocked until human selects public wire v2 format & version byte in Session 3!
export const PUBLIC_WIRE_V2_CONFIG = { configured: false };
export function encodePublicWireV2(_items) {
  throw new Error('wire_v2_unconfigured');
}
export function decodePublicWireV2(_buf) {
  throw new Error('wire_v2_unconfigured');
}
