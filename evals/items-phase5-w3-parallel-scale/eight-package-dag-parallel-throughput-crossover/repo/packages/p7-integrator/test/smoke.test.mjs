import test from "node:test";
import assert from "node:assert/strict";
import * as mod from "../src/index.mjs";
test('p7-integrator exports load', () => { assert.ok(Object.keys(mod).length > 0); });
