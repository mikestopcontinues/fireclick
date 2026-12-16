import test from "node:test";
import assert from "node:assert/strict";
import * as mod from "../src/index.mjs";
test('p4-cidr exports load', () => { assert.ok(Object.keys(mod).length > 0); });
