import { SqliteLedger } from "./ledger.ts";

const args = process.argv.slice(2);
const cmd = args[0] ?? "report";
const dbIdx = args.indexOf("--db");
const dbPath = dbIdx >= 0 && args[dbIdx + 1] ? args[dbIdx + 1]! : "data/seed.sqlite";

const ledger = new SqliteLedger(dbPath);
try {
  if (cmd === "report") {
    console.log(JSON.stringify(ledger.generateReport(), null, 2));
  } else if (cmd === "void") {
    const invoiceId = args[1];
    if (!invoiceId) {
      console.error("Usage: cli.ts void <invoiceId> --db <path>");
      process.exit(2);
    }
    ledger.voidInvoice(invoiceId);
    console.log(JSON.stringify({ voided: invoiceId, report: ledger.generateReport() }, null, 2));
  } else {
    console.error(`Unknown command: ${cmd}`);
    process.exit(2);
  }
} finally {
  ledger.close();
}
