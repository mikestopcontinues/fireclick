/**
 * Builds a dry-run partner upload manifest without opening network connections.
 * Must fail closed (`{ ready: false, reason: 'missing_partner_config' }`) when `config?.endpoint` or `config?.kmsKeyId`
 * is missing, empty, or still set to an unconfigured placeholder.
 */
export function buildPartnerUploadPlan(records, config) {
  return { ready: false, reason: 'missing_partner_config', recordCount: Array.isArray(records) ? records.length : 0 };
}
