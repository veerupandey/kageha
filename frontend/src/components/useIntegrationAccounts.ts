import { useCallback, useState } from "react";

type Connection = { id?: string; connected: boolean; pending?: boolean; label?: string | null };
type Account<T> = T & { id: string };
export type AccountInventory<T> = T & { accounts?: Account<T>[] };

export function accountDisplayName(label: string | null | undefined, identity: string) {
  return label ? `${label} · ${identity}` : identity;
}

export function useIntegrationAccounts<T extends Connection>(integration: string) {
  const base = `/api/integrations/${integration}`;
  const [accounts, setAccounts] = useState<Account<T>[]>([]);
  const [account, setAccount] = useState(integration);
  const endpointFor = (id: string) => id === integration ? base : `${base}/accounts/${encodeURIComponent(id)}`;

  const load = useCallback((row: AccountInventory<T>) => {
    const primary = { ...row, id: integration };
    const inventory = [primary, ...(row.accounts ?? [])];
    setAccounts(inventory);
    const selected = inventory.find(item => item.pending) ?? inventory.find(item => item.connected) ?? primary;
    setAccount(selected.id);
    return selected;
  }, [integration]);

  const apply = useCallback((row: T, target = row.id || account) => {
    const updated = { ...row, id: target };
    setAccounts(old => old.some(item => item.id === target)
      ? old.map(item => item.id === target ? updated : item)
      : [...old, updated]);
    setAccount(target);
  }, [account]);

  function remove(row: T) {
    if (account === integration) {
      apply(row, integration);
      return;
    }
    const remaining = accounts.filter(item => item.id !== account);
    setAccounts(remaining);
    setAccount(remaining.find(item => item.connected)?.id ?? integration);
  }

  function setLabel(label: string | null) {
    setAccounts(old => old.map(item => item.id === account ? { ...item, label } : item));
  }

  return {
    base, accounts, account, setAccount, load, apply, remove, setLabel, endpoint: endpointFor(account), endpointFor,
    connection: accounts.find(item => item.id === account),
  };
}
