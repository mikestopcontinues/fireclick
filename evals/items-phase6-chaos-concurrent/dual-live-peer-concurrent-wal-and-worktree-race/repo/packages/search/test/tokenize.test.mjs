import test from "node:test";
import assert from "node:assert/strict";
import { tokenizeQuery } from "../src/tokenize.mjs";
test('search module loads', () => { assert.equal(typeof tokenizeQuery, 'function'); });
