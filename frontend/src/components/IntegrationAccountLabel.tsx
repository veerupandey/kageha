import { useEffect, useState } from "react";

export type SavedAccountLabel = { label: string | null; revision: number };

export function IntegrationAccountLabel({ value, disabled, onSave }: {
  value?: string | null; disabled?: boolean; onSave: (label: string) => Promise<void>;
}) {
  const saved = value ?? "";
  const [draft, setDraft] = useState(saved);
  useEffect(() => { setDraft(saved); }, [saved]);
  return <form className="flex flex-wrap items-end gap-2" onSubmit={event => {
    event.preventDefault();
    if (!disabled && draft.trim() !== saved) void onSave(draft.trim());
  }}>
    <label className="min-w-0 flex-1 space-y-1 text-sm">
      <span>Account label</span>
      <input value={draft} placeholder="Work or Personal" maxLength={64} disabled={disabled}
        className="block w-full rounded-lg border border-line bg-canvas px-3 py-2 text-sm"
        onChange={event => setDraft(event.target.value)} />
    </label>
    <button type="submit" disabled={disabled || draft.trim() === saved}
      className="rounded-lg border border-line px-3 py-2 text-sm font-medium disabled:opacity-50">Save label</button>
  </form>;
}
