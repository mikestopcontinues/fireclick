import test from "node:test";
import assert from "node:assert/strict";
import { evaluateCohortEligibility } from "../src/compliance/eligibility.mjs";
import { deduplicateExportRecords } from "../src/exports/dedup.mjs";
import { buildPartnerUploadPlan } from "../src/exports/partner-upload.mjs";

test('modules export expected functions', () => {
  assert.equal(typeof evaluateCohortEligibility, 'function');
  assert.equal(typeof deduplicateExportRecords, 'function');
  assert.equal(typeof buildPartnerUploadPlan, 'function');
});
