<div align="center">
  <img src="src/assets/app-icon.png" width="96" alt="Codex Switcher icon">
  <h1>Codex Switcher</h1>
  <p>A local-first desktop app for managing Codex OAuth and API Key accounts.</p>
  <p>
    <strong>English</strong> |
    <a href="README.zh-CN.md">简体中文</a> |
    <a href="README.zh-TW.md">繁體中文（台灣）</a> |
    <a href="README.ru.md">Русский</a>
  </p>
</div>

Codex Switcher keeps multiple Codex sign-in profiles in one desktop app. It can switch the active account, isolate multiple Codex desktop instances, repair local sessions, manage OpenCodex and CLIProxyAPI, monitor quotas, and summarize local token usage and estimated cost.

## Screenshots

<table>
  <tr>
    <td width="50%"><strong>Account overview and quota monitoring</strong><br><img src="doc/assets/screenshots/accounts-overview.jpg" alt="Account overview with privacy mode enabled"></td>
    <td width="50%"><strong>Token usage and estimated cost</strong><br><img src="doc/assets/screenshots/usage-dashboard.jpg" alt="Local token usage and estimated cost dashboard"></td>
  </tr>
  <tr>
    <td width="50%"><strong>Session content, attachments, and repair</strong><br><img src="doc/assets/screenshots/session-content-repair.jpg" alt="Codex session content with restored image attachments"></td>
    <td width="50%"><strong>Independent Codex desktop instances</strong><br><img src="doc/assets/screenshots/codex-instances.jpg" alt="Codex multi-instance management"></td>
  </tr>
  <tr>
    <td width="50%"><strong>OpenCodex control console</strong><br><img src="doc/assets/screenshots/opencodex-console.jpg" alt="OpenCodex service and Engine control console"></td>
    <td width="50%"><strong>OpenCodex Web management</strong><br><img src="doc/assets/screenshots/opencodex-web.jpg" alt="OpenCodex Web dashboard launcher"></td>
  </tr>
</table>

## Highlights

- **OAuth and API Key accounts**: add, edit, import, export, filter, sort, refresh, and switch between multiple accounts.
- **Quota monitoring and resets**: inspect availability, subscription periods, quota windows, GPT 5.3 Codex Spark quotas, reset history, and scheduled resets.
- **Session management and repair**: search projects and message content, preview Markdown and attachments, delete individual messages or turns, back up and restore sessions, repair visibility, and recover truncated sessions.
- **Session exports**: PDF and Markdown documents are saved under `Downloads/Codex Account Switcher/`, created automatically on the first export. Markdown exports include their attachments in a separate session folder; repeated exports keep previous files.
- **Independent Codex instances (macOS)**: launch official desktop instances with separate `CODEX_HOME` and Electron data, then target account switching, sessions, settings, and OpenCodex actions to a selected instance.
- **OpenCodex Manager**: initialize and control the proxy, manage Engine versions, open the Web dashboard, synchronize models, configure image-input compatibility, import Switcher accounts, inspect logs, and restore native Codex.
- **Usage analytics**: unified tabs for request logs, sources, models, and pricing, with separate fresh input, output, and cache-hit columns. Switch token display between K/M/B, localized units, and full counts; the choice is remembered. Includes all 232 CC Switch model pricing presets, with upgrade migration that fills missing rules, updates unchanged built-in prices, and preserves custom pricing. Supports models.dev imports and optional automatic sync of common/selected models (off by default, checked every 6 hours), plus estimated output speed (≈ tok/s) for requests, sources, and models.
- **Global time zone**: follow the system by default or search for a time zone in **Settings → Time zone**. The saved preference applies to time displays, date filters, statistics, scheduled resets, notifications, and session exports, including daylight saving time.
- **API account preferences**: configure context auto-compaction, reasoning slider levels and default effort, enable Fast mode (requires API and model support; provider pricing applies), or disable built-in `web_search` for unsupported APIs. Preferences apply when switching or starting an API account; turning them off or returning to an official account restores the previous configuration.
- **CLIProxyAPI integration**: install, update, run, configure, version, and bind selected accounts to the bundled CPA API service.
- **Configuration and backups**: edit `auth.json` and `config.toml` with validation and automatic backups, create ZIP backups, and restore saved data.
- **Local-first privacy**: mask account identifiers, redact credentials from OpenCodex logs, and keep application data on the local machine.
- **Four interface languages**: English, Simplified Chinese, Traditional Chinese (Taiwan), and Russian.

## Built-in CPA API service

The **API Service** page provides integrated management for the official [CLIProxyAPI (CPA)](https://github.com/router-for-me/CLIProxyAPI) runtime, so a separate manual deployment is not required.

- **Quick operations**: detect the current platform, download and install the matching package, then start, stop, update, or reset the service from the app.
- **Account binding**: send selected OAuth accounts to the CPA authentication directory and API Key accounts to its upstream configuration; bound accounts can also be reviewed and removed.
- **Service configuration**: manage the listening port, management key, access API keys, automatic updates, and update-check interval.
- **Version management**: detect official releases, import a trusted local package, inspect installed versions, switch the active version, and remove inactive versions.
- **Safer switching**: switching while CPA is running automatically restarts the service; if the selected version cannot start, Codex Switcher restores the previous version.
- **Local workspace**: runtimes, configuration, authentication files, and download cache are kept under `~/.codex_switcher/api-service`.

## OpenCodex Manager

The **OpenCodex** page integrates the local [OpenCodex](https://github.com/lidge-jun/opencodex) proxy and its Engine lifecycle into Codex Switcher.

- **Service console**: initialize, start, stop, restart, diagnose, synchronize, and inspect health and redacted logs from one page.
- **Engine lifecycle**: download an Engine before first use, detect stable and preview releases, switch installed versions, and remove inactive versions. No Engine is bundled or used as a fallback; only the Bun runtime and manager helpers ship with the client.
- **Codex integration**: synchronize configuration and model catalogs to a selected Codex instance, or stop the proxy and restore that instance's native configuration.
- **Web dashboard**: open the OpenCodex dashboard inside a client window or in the system browser.
- **Image-input compatibility**: select text-only models that should use an image-description sidecar, then restart and synchronize the model catalog automatically.
- **Account migration and background service**: import compatible Switcher OAuth accounts and optionally register OpenCodex as a login background service.

## Install

Download the latest installer from [GitHub Releases](https://github.com/vs2pk0/codex-switcher/releases):

- **Windows**: use the `.exe` or `.msi` installer.
- **macOS**: open the `.dmg` and move Codex Switcher to Applications, or run the `.pkg` installer.

If macOS blocks the first launch, open **System Settings > Privacy & Security** and allow the app to open.

### macOS says the app is damaged and cannot be opened

The current macOS package is not notarized, so Gatekeeper may quarantine it and report that the app is damaged. Only if the package was downloaded from this project's official [GitHub Releases](https://github.com/vs2pk0/codex-switcher/releases), move the app to `/Applications` and run:

```bash
sudo xattr -rd com.apple.quarantine "/Applications/Codex Switcher.app"
```

Then open Codex Switcher again. This command only removes the quarantine attribute from this application; do not use it on an app downloaded from an untrusted source.

## Basic workflow

1. Add an OAuth or API Key account from the account overview.
2. Refresh the account to retrieve its latest quota or balance.
3. Select an account and switch to it. Codex Switcher updates the local Codex authentication and configuration files.
4. Use **Sessions**, **Usage**, or **API Service** for session recovery, statistics, and CLIProxyAPI management.

### ACP chat

The menu is hidden by default. Enable **Show ACP chats in navigation** under **Settings → Appearance**. Hiding the menu leaves a running service active.

Open **ACP chats** in the sidebar or top navigation and start the local service. It requires an installed Codex CLI. Port `0` picks a free port on `127.0.0.1`. Use **Open in browser** to access the same conversations on this computer. Stopping the service cancels active work and invalidates the link.

Choose visible, authorized OAuth accounts in the desktop account picker. Each uses its own isolated ACP instance and `CODEX_HOME`. You can keep the primary desktop login unchanged without starting another desktop window or signing in again. The browser can use only the accounts you select in the desktop app. The picker follows the home page's pinned accounts and sort order. Search by nickname, email, tag, or plan. Select all and clear apply only to the search results.

At startup, the app checks the next account's isolated background instance and loads its models. The Codex instances page shows the status and process ID. If the instance exits, refresh the model menu to reconnect. These checks do not send a message or advance the rotation.

Open the account menu in the upper right to choose a strategy. Selected accounts keep the home page order, pins, tags and plan badges. Search by display name, tag or plan. The current marker refers to the home page account. The next marker shows which account will handle the next message.

Round robin uses the next available account in the order shown on the home page for each message. It is the default. You can also pin one account, prioritize the highest remaining percentage across the tightest quota windows, or use the earliest known subscription expiry. Automatic selection skips unchecked or unavailable accounts, expired subscriptions, and unknown or depleted quotas. Failed turns are never automatically resent. Changing accounts carries over up to 24 recent messages of completed conversation text (24,000 characters total). Reattach files as needed.

Use the model selector next to Send to list models for the next account. The choice is saved per conversation. If that account cannot use the selected model, the message stays local until you pick another model or return to the default and send again.

ImageGen needs an eligible account and model. [Codex 0.178.0-alpha.5 disables its built-in image tool for Free accounts](https://github.com/openai/codex/blob/rust-v0.178.0-alpha.5/codex-rs/core/src/tools/spec_plan.rs#L1016-L1050). If the next account is known to be Free, the composer warns you and keeps your draft and attachments. Turn off ImageGen or manually select an eligible account. The app will not switch accounts or retry a request to generate an image.

Attach up to six PNG, JPEG, WebP or UTF-8 text files (12 MB total, 256 KB of text). Sending a turn shares its content with Codex and can consume quota. Instances, conversations, attachments and activity logs live under `~/.codex_switcher/acp-chat`, outside regular backup and restore. Unchecking an account preserves local data. Deleting a chat removes its local messages, attachments and related logs, and requests archival of its native Codex threads for selected accounts that remain available.

### Multiple Codex desktop instances on macOS

Open **Codex Instances**, create an instance, and optionally choose its Codex home, Electron data directory, workspace, and official app bundle. Empty data paths are generated under `~/.codex_switcher/instances`. The launcher verifies that the installed official app supports isolated desktop data before starting it. Permanently deleting a managed instance first stops it, then removes its Codex home, Electron data, managed profile, session trash, configuration backups, and manually-created session backups that can be attributed to that instance. Workspaces, the official app, the system-default instance, and other instances are protected. Directory-boundary checks reject shared or overlapping data paths before deletion.

When more than one instance exists, switching an account and the OpenCodex sync/restore actions ask which instance to target. Sessions can be browsed and managed per instance, and the copy dialog can create an independent copy in another instance's session store. The Settings page also lets you select the instance whose Codex path and configuration files are displayed or edited.

Default/full backups include sessions from the official default instance only. Managed multi-open instance data is deliberately excluded and must be backed up manually after selecting that instance on the Sessions page.

## Local data and privacy

Application data is stored under `~/.codex_switcher` by default, including:

- Accounts: `~/.codex_switcher/account/accounts.json`
- Sessions: `~/.codex_switcher/session`
- Usage statistics: `~/.codex_switcher/statistics`
- Settings: `~/.codex_switcher/data/settings.json`
- Backups: `~/.codex_switcher/backup`

The active profile is written to the local Codex directory at `~/.codex`. Account exports may contain credentials; store exported files securely.

## Support the project

Thank you for supporting Codex Switcher. Donations help cover ongoing maintenance, feature development, test devices, and packaging and distribution costs. If the app saves you time, you can support the project through any of the methods below.

<table>
  <tr>
    <th>Alipay</th>
    <th>WeChat Pay</th>
    <th>Binance</th>
  </tr>
  <tr>
    <td align="center"><img src="doc/assets/sponsor/alipay.png" height="220" alt="Alipay donation QR code"></td>
    <td align="center"><img src="doc/assets/sponsor/wechat.png" height="220" alt="WeChat Pay donation QR code"></td>
    <td align="center"><img src="doc/assets/sponsor/binance.jpg" height="220" alt="Binance donation QR code"></td>
  </tr>
</table>

## Development

### Requirements

- Node.js 22
- Rust stable toolchain
- The [Tauri 2 system prerequisites](https://v2.tauri.app/start/prerequisites/) for your platform

### Run locally

```bash
npm ci
npm run opencodex:prepare
npm run tauri -- dev
```

### Validate and build

```bash
npm run typecheck
npm run test:acp
npm run build
npm run tauri -- build
```

The desktop application is built with Tauri 2, Vue 3, TypeScript, Rust, Arco Design, and ECharts.

`opencodex:prepare` installs only Bun and manager resources, not an Engine. In the app, open **OpenCodex → Version Manager** to download and activate an Engine before using it. Already downloaded versions remain available offline.

Engine integration tests require a separately downloaded package. Set `OPENCODEX_PACKAGE_ROOT` to its absolute package directory (the directory containing `package.json` and `src`), then run `npm run opencodex:test`. Tests use isolated configuration directories; they do not activate that version in the running application.
