import test from "node:test";
import assert from "node:assert/strict";
import { dispatchEvent } from "../src/delivery/dispatcher.mjs";
test('dispatcher loads', () => { assert.equal(typeof dispatchEvent, 'function'); });
