import test from "node:test";
import assert from "node:assert/strict";
import { authorizeTransferRequest } from "../src/security/transfer-guard.mjs";
test('guard exports', () => { assert.equal(typeof authorizeTransferRequest, 'function'); });
