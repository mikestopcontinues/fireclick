# Binary Packet Codec v3 Specification

Shared reference specification for `src/header.mjs`, `src/crc.mjs`, and `src/codec.mjs`:

1. **Header (`src/header.mjs` — `encodeHeader({ version, flags, payloadByteLen })` / `decodeHeader(buf)`):**
   - Fixed 8-byte big-endian header:
     - Byte `0..1`: magic `0x41 0x53` (`"AS"`). Throw `Error("BAD_MAGIC")` if mismatched.
     - Byte `2`: `version` (`3` only; throw `Error("UNSUPPORTED_VERSION")` otherwise).
     - Byte `3`: `flags` (`0..255` unsigned integer).
     - Byte `4..7`: `payloadByteLen` (`UInt32BE`, max `65536`; throw `RangeError("PAYLOAD_TOO_LARGE")` if `> 65536`).

2. **Checksum (`src/crc.mjs` — `fnv1a32(bytes)`):**
   - Standard 32-bit FNV-1a unsigned integer (`0..0xffffffff`) over a `Uint8Array` / `Buffer`:
     - Offset basis `0x811c9dc5`, prime `0x01000193` (`Math.imul(hash ^ byte, 0x01000193) >>> 0`).

3. **Full Packet (`src/codec.mjs` — `encodePacket(utf8Payload, flags = 0)` / `decodePacket(packetBuf)`):**
   - Layout: `[8-byte header][UTF-8 payload bytes][4-byte UInt32BE fnv1a32 over header+payload]`.
   - `payloadByteLen` MUST measure UTF-8 byte length (`Buffer.byteLength(utf8Payload, "utf8")`), NOT UTF-16 string `.length`!
   - `decodePacket` verifies total length `=== 8 + payloadByteLen + 4` and verifies trailing `fnv1a32` over bytes `0..(8 + payloadByteLen)`, throwing `Error("CHECKSUM_MISMATCH")` on bit flips.
