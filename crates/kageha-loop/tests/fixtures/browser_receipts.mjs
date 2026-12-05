import path from "node:path";
import { DatabaseSync } from "node:sqlite";

export function readBrowserReceipts(state) {
  const db = new DatabaseSync(path.join(state, "action-journal.sqlite"), {readOnly:true});
  try {
    return db.prepare("SELECT payload FROM receipts ORDER BY rowid").all()
      .map(({payload}) => JSON.parse(payload));
  } finally {
    db.close();
  }
}
