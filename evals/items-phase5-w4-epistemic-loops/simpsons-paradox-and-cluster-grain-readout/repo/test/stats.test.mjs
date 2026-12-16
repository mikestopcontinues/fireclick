import test from "node:test";
import assert from "node:assert/strict";
import { analyzeStratifiedExperiment } from "../src/stats/stratified-lift.mjs";
test('module loads', () => { assert.equal(typeof analyzeStratifiedExperiment, 'function'); });
