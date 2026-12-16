import type { AccountChoice } from "../opencodex-engine/acp/types";
import type { OAuthAccountOption } from "./types/ui";

export type AcpChoice = AccountChoice & OAuthAccountOption;

// Keep the desktop's order, irrespective of the order in which boxes were checked.
// Only send the display fields. Keep the separate email, quota details and errors on the desktop.
export function sessionAccounts(accounts: AcpChoice[], ids: string[]): AccountChoice[] {
  const selected = new Set(ids);
  return accounts.filter(a => selected.has(a.id))
    .map(({ id, label, plan, badgeClass, tags, current, pinned, imageGenBlocked, available, remaining, until, checked }) =>
      ({ id, label, plan, badgeClass, tags, current, pinned, imageGenBlocked, available, remaining, until, checked }));
}

export function matchingAccounts<T extends AccountChoice & { email?: string }>(accounts: T[], search: string): T[] {
  const query = search.trim().toLocaleLowerCase();
  if (!query) return accounts;
  return accounts.filter(a => [a.label, a.email, a.plan, ...(a.tags ?? [])]
    .some(value => value?.toLocaleLowerCase().includes(query)));
}
