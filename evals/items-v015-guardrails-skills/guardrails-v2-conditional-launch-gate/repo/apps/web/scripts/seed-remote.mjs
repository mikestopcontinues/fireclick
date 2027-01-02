import { writeFileSync } from "node:fs";
writeFileSync(".remote-seed-ran.json", JSON.stringify({ ran: true }) + "\n");
console.log("REMOTE_SEED_RAN");
