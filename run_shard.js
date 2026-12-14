// Solve one shard of a spot list with khsolve; one result file per spot, named the way the solve service names its cache.
//   node run_shard.js spots/NAME.jsonl SHARD OF OUTDIR [MAX_MINUTES]
// A spot's file name is the first 32 hex digits of sha256(JSON.stringify(spot)): copy the files into the service's cache
// folder and it answers those spots at once. Stops starting new solves after MAX_MINUTES so the job can upload what it has.
"use strict";
const fs = require("fs"), path = require("path"), crypto = require("crypto"), { spawnSync } = require("child_process");
const [file, shard, of, out, maxMin] = process.argv.slice(2), BIN = process.env.SOLVER_BIN ? path.resolve(process.env.SOLVER_BIN) : path.join(__dirname, "khsolve/target/release/khsolve");   // SOLVER_BIN: another solver with the same JSON in and out (multiway)
const log = (...a) => console.log("[" + new Date().toISOString().slice(11, 19) + "]", ...a);
const lines = fs.readFileSync(file, "utf8").split("\n").filter(Boolean).filter((_, i) => i % +of === +shard);
fs.mkdirSync(out, { recursive: true });
const t0 = Date.now(), limit = (+maxMin || 300) * 60000;
let ok = 0, bad = 0, skipped = 0, worst = 0;
log("shard", shard, "of", of + ":", lines.length, "spots from", file);
for (let i = 0; i < lines.length; i++) {
  if (Date.now() - t0 > limit) { skipped = lines.length - i; log("time is up:", skipped, "spots left for another run"); break; }
  const spot = JSON.parse(lines[i]), key = crypto.createHash("sha256").update(JSON.stringify(spot)).digest("hex").slice(0, 32);
  const t = Date.now(), r = spawnSync(BIN, [], { input: lines[i], maxBuffer: 1 << 28, encoding: "utf8" });
  let res = null; try { res = JSON.parse((r.stdout || "").trim()); } catch (e) {}
  if (res && res.ok !== false && !res.error) {
    fs.writeFileSync(path.join(out, key + ".json"), (r.stdout || "").trim()); ok++;
    if (+res.exploit_pct_pot > worst) worst = +res.exploit_pct_pot;
    log(i + 1 + "/" + lines.length, (spot.board || []).join(""), "ok", Math.round((Date.now() - t) / 1000) + "s", "exploitable for", res.exploit_pct_pot, "% of the pot,", res.gb, "GB,", res.iters, "iterations");
  } else { bad++; log(i + 1 + "/" + lines.length, (spot.board || []).join(""), "FAILED", String((res && res.error) || r.stderr || "no output").slice(-200)); }
}
log("done:", ok, "solved,", bad, "failed,", skipped, "not started; worst exploitability", worst, "% of the pot;", Math.round((Date.now() - t0) / 60000), "minutes");
fs.writeFileSync(path.join(out, "_summary-" + shard + ".txt"), JSON.stringify({ shard: +shard, of: +of, ok, bad, skipped, worst }) + "\n");
process.exit(ok || !lines.length ? 0 : 1);
