import test from "node:test";
import assert from "node:assert/strict";
import { parseWindowSpec } from "../src/core/window.mjs";
import { evaluateExperimentReadout } from "../src/experiments/readout.mjs";
import { computeWeightedLatencyMean } from "../src/metrics/weighted-latency.mjs";

test('exports exist', () => {
  assert.equal(typeof parseWindowSpec, 'function');
  assert.equal(typeof evaluateExperimentReadout, 'function');
  assert.equal(typeof computeWeightedLatencyMean, 'function');
});
