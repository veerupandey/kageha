export function IntegrationAccountPicker({ service, accounts, value, disabled, onChange }: {
  service: string; accounts: { id: string; label: string }[]; value: string;
  disabled?: boolean; onChange: (account: string) => void;
}) {
  return <label className="min-w-0 flex-1 space-y-1 text-sm">
    <span>{service} account</span>
    <select className="block w-full truncate rounded-lg border border-line bg-canvas px-3 py-2 text-sm"
      value={value} disabled={disabled} onChange={event => onChange(event.target.value)}>
      {accounts.map(account => <option key={account.id} value={account.id}>{account.label}</option>)}
    </select>
  </label>;
}
