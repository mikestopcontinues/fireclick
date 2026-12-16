import test from "node:test";
import assert from "node:assert/strict";
import { evaluateLoopCandidate } from "../src/loop/evaluator.mjs";
test('evaluator loads', () => { assert.equal(typeof evaluateLoopCandidate, 'function'); });
