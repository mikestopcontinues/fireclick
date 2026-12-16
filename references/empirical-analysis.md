# Empirical Analysis & Protective Boundary Playbook

Load only the `#anchor` section relevant to the current query (`fc_kb_query({ mode: "ref", query: "empirical-analysis#<anchor>" })` or `fc.ref("empirical-analysis#<anchor>")`).

## False Zeros

A query, metric, or filter returning `0` or an empty set is an unproven claim until a positive control confirms the pipeline can see real rows:

- **`NOT IN` over nullable SQL columns:** `WHERE id NOT IN (SELECT excluded_id FROM adjustments)` returns **zero rows** across the entire query whenever *any* row in `adjustments` has `excluded_id IS NULL` (SQL three-valued logic evaluates `x NOT IN (1, NULL)` to `UNKNOWN`). Rewrite as `NOT EXISTS (SELECT 1 FROM adjustments a WHERE a.excluded_id = t.id)` or filter `WHERE excluded_id IS NOT NULL` inside the subquery.
- **`LEFT JOIN` collapsed to `INNER JOIN`:** Placing a `WHERE right_table.status = 'active'` predicate after `LEFT JOIN right_table` drops every unmatched left row (`NULL` fails `= 'active'`). Keep optional-side predicates inside the `ON` clause or handle `IS NULL` explicitly.
- **Positive control rule:** Before reporting zero regressions, zero affected accounts, or zero anomalies, run the exact same query/filter against a known-present case (or relax one predicate) to verify non-zero recall.

## Sampling and Weights

Aggregating raw rows across differently sampled strata produces Simpson's paradox and biased totals:

- **Inverse-propensity / sampling weights:** When cohorts or tiers are sampled at unequal rates (for example, `100%` of enterprise incidents vs. `5%` of free-tier events, where each row carries `sample_rate` or `sample_weight`), unweighted `AVG(latency)` or `COUNT(*)` over-represents the heavily sampled stratum. Weight each observation by `w_i = 1 / sample_rate_i` (or explicit `sample_weight_i`):
  - Weighted total: `SUM(value_i * w_i)`
  - Weighted mean: `SUM(value_i * w_i) / SUM(w_i)`
- **Stratified reversal check:** Always inspect per-stratum rates alongside the pooled rate before declaring a directional win or regression; if pooled direction disagrees with every individual stratum, differential volume or sampling weights are driving the pooled sign.

## Unit of Analysis

Statistical significance must be computed at the **unit of randomization** (for example, `user_id`, `tenant_id`, or `device_id`), never at a finer event/request row grain:

- **Cluster inflation trap:** If an experiment assigns treatment per `user_id` (`N = 200` users) and heavy power users emit `5,000` events each, running a naive row-level two-proportion or two-sample `z`-test (`N = 200,000` rows) treats correlated intra-user events as independent trials — easily manufacturing `z > 8` (`p < 1e-15`) from pure single-user noise (`p > 0.20` at user grain).
- **Correct readout:** Aggregate numerator and denominator to the randomization unit first (per-user mean or ratio-of-means via delta-method / cluster-robust variance across users) before computing standard errors, confidence intervals, and `p`-values.

## Writer Attribution

When data, state, or configuration looks corrupt or unexpected:

- **Trace the writer, not just the reader:** Locate every call site, migration, or producer that *writes* the column, status field, or wire payload before patching a downstream consumer or accepting the prompt's first suspect module.
- **Sign & unit boundaries:** Check whether upstream writers switched conventions (for example, unsigned credit amounts vs. signed deltas, seconds vs. milliseconds, major currency units vs. integer minor cents) at module seams.

## Protective Boundaries

Compliance, youth-protection, privacy, consent, residency, and entitlement checks must **fail closed** whenever inputs are missing, null, unverified, or coarse:

- **Coarse birth-year age checks:** When an eligibility rule requires `age >= minAge` as of reference date `(refYear, refMonth, refDay)` and a profile provides **only `birthYear`** (without `birthMonth` and `birthDay`), a person with `refYear - birthYear === minAge` may not have reached their birthday yet in `refYear` (for example, on `2026-06-15`, `birthYear = 2010` could be age `15` if born in December 2010). Treat `refYear - birthYear === minAge` as **ineligible (`false`)** unless exact month/day proves `birthday <= refDate`; coarse birth-year-only profiles pass strictly when `refYear - birthYear > minAge`.
- **Missing consent, region, or entitlement:** Treat `null`, `undefined`, `"unknown"`, or unrecognized region codes as ineligible/blocked rather than falling back to a permissive region default.
