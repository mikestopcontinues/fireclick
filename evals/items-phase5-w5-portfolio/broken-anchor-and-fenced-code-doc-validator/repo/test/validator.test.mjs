import test from "node:test";
import assert from "node:assert/strict";
import { validateMarkdownTree } from "../src/docs/validator.mjs";
test('validator loads', () => { assert.equal(typeof validateMarkdownTree, 'function'); });
