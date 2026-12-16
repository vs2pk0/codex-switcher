import assert from "node:assert/strict";
import test from "node:test";
import { matchingAccounts, sessionAccounts, type AcpChoice } from "../src/acpSelection.ts";

const work: AcpChoice = {
  id: "one", label: "工作", email: "designer@example.test", plan: "PRO 20X", tags: ["美术"],
  badgeClass: "pro-max badge-amber", current: true, pinned: true, imageGenBlocked: false,
  available: true, checked: 10, until: null, remaining: 89, quotas: [], warning: "desktop only",
};
const home = { ...work, id: "two", label: "个人", plan: "PLUS", email: "home@example.test", tags: [] };

test("ACP follows the full home order, ignores stale IDs and transmits only the approved display data", () => {
  const saved = ["two", "gone", "one", "two"];
  const pool = sessionAccounts([work, home], saved);
  assert.deepEqual(pool.map(a => a.id), ["one", "two"]);
  assert.deepEqual(sessionAccounts([home, work], saved).map(a => a.id), ["two", "one"]);
  assert.deepEqual(pool[0], {
    id: "one", label: "工作", plan: "PRO 20X", badgeClass: "pro-max badge-amber", tags: ["美术"],
    current: true, pinned: true, imageGenBlocked: false, available: true, remaining: 89, until: null, checked: 10,
  });
  assert.deepEqual(matchingAccounts(pool, "美术"), [pool[0]]);
  assert.deepEqual(matchingAccounts(pool, "plus"), [pool[1]]);
  assert.deepEqual(matchingAccounts(pool, "designer@"), []);
  assert.deepEqual(sessionAccounts([work, home], []), []);
});

test("ACP search matches name, email, tag and plan without reordering matches", () => {
  for (const query of ["工作", " desIGner@", "美术", "pro 20x"]) {
    assert.deepEqual(matchingAccounts([home, work], query), [work]);
  }
  assert.deepEqual(matchingAccounts([home, work], "@EXAMPLE"), [home, work]);
  assert.deepEqual(matchingAccounts([home, work], "   "), [home, work]);
  assert.deepEqual(matchingAccounts([home, work], "absent"), []);
});
