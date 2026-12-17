// Start a 24-hour Kageha usage sample. Re-running during a sample keeps its deadline.
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const root = process.env.KAGEHA_DATA_DIR || path.join(os.homedir(), ".kageha-local");
const token = fs.readFileSync(path.join(root, "api.token"), "utf8").trim();
const res = await fetch("http://127.0.0.1:8788/api/bootstrap", {
  headers: { Authorization: `Bearer ${token}` },
  signal: AbortSignal.timeout(10_000),
});
if (!res.ok) throw new Error(`bootstrap HTTP ${res.status}`);
const models = (await res.json())?.models?.all ?? [];
const providers = [...new Set(
  models
    .filter((m) => m?.ready && m?.supported && /^[A-Za-z0-9_.-]{1,64}$/.test(m.provider ?? ""))
    .map((m) => m.provider),
)].sort();

const dbPath = path.join(root, "application", "native-chats.sqlite");
const now = Date.now();
const end = now + 86_400_000;
const sql = [
  "BEGIN IMMEDIATE;",
  "CREATE TABLE IF NOT EXISTS ui_cache_roster(start_ms INTEGER,provider TEXT,PRIMARY KEY(start_ms,provider));",
  `INSERT INTO ui_cache_window(id,start_ms,end_ms) VALUES(1,${now},${end}) ON CONFLICT(id) DO UPDATE SET start_ms=excluded.start_ms,end_ms=excluded.end_ms WHERE ui_cache_window.end_ms <= ${now};`,
  ...providers.map((p) => `INSERT OR IGNORE INTO ui_cache_roster SELECT start_ms,'${p}' FROM ui_cache_window WHERE id=1;`),
  "COMMIT;",
  "SELECT datetime(start_ms/1000,'unixepoch','localtime'), datetime(end_ms/1000,'unixepoch','localtime') FROM ui_cache_window WHERE id=1;",
].join("\n");
const out = execFileSync("sqlite3", [dbPath], { input: sql, encoding: "utf8" }).trim();
const [startLocal, endLocal] = out.split("|");
console.log(`Start ${startLocal}\nEnd ${endLocal}`);
