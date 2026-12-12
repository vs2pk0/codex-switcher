const bundleFormat = "codex-switcher-platform-accounts";
const bundleVersion = 1;

export interface PlatformAccountJson {
  extensionId: string;
  platform: string;
  json: string;
}

type PlatformAccountImport =
  | { kind: "provider"; json: string; count: number }
  | { kind: "bundle"; accounts: PlatformAccountJson[] };

export function exportPlatformAccountJson(accounts: readonly PlatformAccountJson[]): string {
  // Keep the original provider JSON text so that large numeric IDs round-trip exactly.
  return JSON.stringify({ format: bundleFormat, version: bundleVersion, accounts }, null, 2);
}

export function parsePlatformAccountImport(text: string): PlatformAccountImport {
  const json = text.trim();
  const value = parseJson(json);
  if (!isObject(value) || value.format !== bundleFormat) {
    const count = accountCount(value);
    if (count) return { kind: "provider", json, count };
    throw new Error("请输入有效的账号 JSON。");
  }

  if (value.version !== bundleVersion) throw new Error("此批量账号 JSON 版本暂不支持。");
  if (!Array.isArray(value.accounts) || !value.accounts.length) {
    throw new Error("批量账号 JSON 中没有账号。");
  }
  const accounts = value.accounts.map((account: unknown) => {
    if (!isObject(account) || typeof account.extensionId !== "string" || !account.extensionId ||
        typeof account.platform !== "string" || !account.platform || typeof account.json !== "string") {
      throw new Error("请输入有效的账号 JSON。");
    }
    const json = account.json.trim();
    if (accountCount(parseJson(json)) !== 1) throw new Error("请输入有效的账号 JSON。");
    return { extensionId: account.extensionId, platform: account.platform, json };
  });
  return { kind: "bundle", accounts };
}

function parseJson(json: string): unknown {
  try {
    return JSON.parse(json);
  } catch {
    // JSON parser errors may include part of a credential.
    throw new Error("请输入有效的账号 JSON。");
  }
}

function isObject(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function accountCount(value: unknown): number {
  const rows = Array.isArray(value) ? value
    : isObject(value) && Array.isArray(value.accounts) ? value.accounts : [value];
  return rows.every(isObject) ? rows.length : 0;
}
