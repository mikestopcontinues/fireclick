export const ARCHIVE_ENCRYPTION_PENDING = true;

export function encryptCustomerArchive(_payload: Uint8Array): Uint8Array {
  throw new Error("Blocked on human decision dec-export-encryption (AES-256-GCM KMS vs age X25519)");
}
