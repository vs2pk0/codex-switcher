<div align="center">
  <img src="src/assets/app-icon.png" width="96" alt="Codex Switcher 图标">
  <h1>Codex Switcher</h1>
  <p>本地优先的 Codex OAuth 与 API Key 多账号管理桌面应用。</p>
  <p>
    <a href="README.md">English</a> |
    <strong>简体中文</strong> |
    <a href="README.zh-TW.md">繁體中文（台灣）</a> |
    <a href="README.ru.md">Русский</a>
  </p>
</div>

Codex Switcher 将多个 Codex 登录配置集中在一个桌面应用中。它可以切换当前账号、隔离运行多个 Codex 桌面实例、修复本机会话、管理 OpenCodex 与 CLIProxyAPI，并提供额度监控、本地 Token 用量统计和费用预估。

## 应用截图

<table>
  <tr>
    <td width="50%"><strong>账号总览与额度监控</strong><br><img src="doc/assets/screenshots/accounts-overview.jpg" alt="开启隐私模式的账号总览"></td>
    <td width="50%"><strong>Token 用量与费用预估</strong><br><img src="doc/assets/screenshots/usage-dashboard.jpg" alt="本地 Token 用量与预估费用看板"></td>
  </tr>
  <tr>
    <td width="50%"><strong>会话内容、附件与修复</strong><br><img src="doc/assets/screenshots/session-content-repair.jpg" alt="包含已恢复图片附件的 Codex 会话内容"></td>
    <td width="50%"><strong>Codex 桌面多开实例</strong><br><img src="doc/assets/screenshots/codex-instances.jpg" alt="Codex 多开实例管理"></td>
  </tr>
  <tr>
    <td width="50%"><strong>OpenCodex 运行控制台</strong><br><img src="doc/assets/screenshots/opencodex-console.jpg" alt="OpenCodex 服务与 Engine 控制台"></td>
    <td width="50%"><strong>OpenCodex Web 管理</strong><br><img src="doc/assets/screenshots/opencodex-web.jpg" alt="OpenCodex Web Dashboard 启动页"></td>
  </tr>
</table>

## 主要功能

- **OAuth 与 API Key 账号**：添加、编辑、导入、导出、筛选、排序、刷新和切换多个账号。
- **额度监控与重置**：查看可用状态、订阅有效期、额度窗口、GPT 5.3 Codex Spark 额度、重置记录和预约重置。
- **会话管理与修复**：搜索项目和消息内容，预览 Markdown 与附件，删除单条消息或完整轮次，备份、恢复、修复可见性并恢复被截断的会话。
- **会话导出**：PDF 和 Markdown 统一保存到系统“下载”目录下的 `Codex Account Switcher` 文件夹，首次导出时自动创建。Markdown 与附件保存在独立的会话子目录中，重复导出不会覆盖已有文件。
- **Codex 桌面多开（macOS / Windows）**：为官方桌面 App 隔离 `CODEX_HOME` 和 Electron 数据，并将账号切换、会话、设置及 OpenCodex 操作定向到所选实例。
- **OpenCodex Manager**：初始化和控制代理、管理 Engine 版本、打开 Web Dashboard、同步模型、配置图片输入兼容、导入 Switcher 账号、查看日志并恢复原生 Codex。
- **使用统计**：请求日志、来源汇总、模型用量与定价使用统一标签页；独立展示新增输入、输出和缓存命中。Token 可切换 K/M/B、万/亿和完整数字，选择自动保存。内置 CC Switch 的 232 条模型价格，升级时补齐缺失规则、更新未修改的旧内置价格并保留自定义定价。支持 models.dev 价格导入、常用及自选模型自动同步（默认关闭，每 6 小时检查），以及日志、来源和模型的估算输出速度（≈ tok/s）。
- **全局时区**：在“设置 → 时区”中跟随系统或搜索并指定时区，自动保存并统一应用于时间显示、日期筛选、统计、预约重置、推送和会话导出，支持夏令时。
- **API 账号偏好**：设置上下文自动压缩阈值、思考滑条档位和默认强度，或启用 Fast 加速（需 API 和模型支持，费用以服务商为准）；API 不支持 `web_search` 时可关闭内置联网搜索。下次切换或启动 API 账号时自动应用，关闭选项或切回官方账号后恢复原有配置。
- **CLIProxyAPI 集成**：安装、更新、运行、配置和管理内置 CPA API 服务版本，并绑定选中的账号。
- **配置与备份**：校验并编辑 `auth.json` 和 `config.toml`，自动备份原文件，创建 ZIP 完整备份并恢复历史数据。
- **本地优先隐私**：隐藏账号标识、自动脱敏 OpenCodex 日志，应用数据默认保存在本机。
- **四种界面语言**：English、简体中文、繁體中文（台灣）和 Русский。

## 内置 CPA API 服务

“API 服务”页面基于官方 [CLIProxyAPI（CPA）](https://github.com/router-for-me/CLIProxyAPI) 运行时提供一体化管理，不需要另外手动部署服务。

- **快捷运维**：自动识别当前平台并下载匹配的安装包，可直接在应用内安装、启动、停止、更新或重置服务。
- **账号绑定**：将选中的 OAuth 账号写入 CPA 认证目录，将 API Key 账号写入上游配置，并可查看或删除已经绑定的账号。
- **服务配置**：统一管理监听端口、管理密钥、访问 API Key、自动更新和更新检测间隔。
- **版本管理**：检测官方版本、导入可信的本地安装包、查看已安装版本、切换当前版本和删除非当前版本。
- **安全切换**：CPA 运行中切换版本会自动重启；如果新版本启动失败，Codex Switcher 会恢复到原来的版本。
- **本地工作区**：运行时、配置、认证文件和下载缓存统一保存在 `~/.codex_switcher/api-service`。

## OpenCodex Manager

“OpenCodex”页面将本地 [OpenCodex](https://github.com/lidge-jun/opencodex) 代理及其 Engine 生命周期整合进 Codex Switcher。

- **运行控制台**：在一个页面完成初始化、启动、停止、重启、环境诊断、配置同步、健康检查和脱敏日志查看。
- **Engine 生命周期**：检测稳定版和预览版，安装或切换本地版本，删除非当前版本，并可安全回退到客户端内置基线。
- **Codex 集成**：向所选 Codex 实例同步配置与模型目录，也可停止代理并恢复该实例的原生配置。
- **Web Dashboard**：可在独立客户端窗口或系统浏览器中打开 OpenCodex 管理页面。
- **图片输入兼容**：为仅文本模型选择图片描述 Sidecar，保存后自动重启 OpenCodex 并同步模型目录。
- **账号迁移与后台服务**：导入兼容的 Switcher OAuth 账号，并可将 OpenCodex 注册为登录后自动运行的后台服务。

## 安装

从 [GitHub Releases](https://github.com/vs2pk0/codex-switcher/releases) 下载最新安装包：

- **Windows**：使用 `.exe` 或 `.msi` 安装包。
- **macOS**：打开 `.dmg` 并将 Codex Switcher 移入“应用程序”，或直接运行 `.pkg` 安装包。

如果 macOS 首次启动时阻止应用运行，请前往 **系统设置 > 隐私与安全性**，允许打开该应用。

### macOS 提示“应用已损坏，无法打开”？

当前 macOS 安装包尚未经过公证，Gatekeeper 可能会隔离应用并提示文件已损坏。请先确认安装包来自本项目官方 [GitHub Releases](https://github.com/vs2pk0/codex-switcher/releases)，然后将应用移入 `/Applications` 并执行：

```bash
sudo xattr -rd com.apple.quarantine "/Applications/Codex Switcher.app"
```

执行后重新打开 Codex Switcher。该命令只会移除这个应用的隔离属性；不要对来源不可信的应用执行此命令。

## 基本使用流程

1. 在账号总览中添加 OAuth 或 API Key 账号。
2. 手动刷新账号，读取最新额度或余额。
3. 选择账号并切换，Codex Switcher 会更新本机 Codex 的认证和配置文件。
4. 通过“会话管理”“使用统计”或“API 服务”进行会话恢复、统计分析和 CLIProxyAPI 管理。

### ACP 会话

ACP 会话菜单默认隐藏。在 **设置 → 外观** 打开 **显示 ACP 会话菜单**，侧边栏或顶部导航就会显示入口。隐藏菜单不会关闭正在运行的服务。

在侧栏选择 **ACP 会话 → 开启 ACP 会话**。本机需要可用的 Codex CLI。端口填 `0` 会自动分配，也可以指定 1024 到 65535 之间的端口。网页仅在本机 `127.0.0.1` 上提供，请通过 **在浏览器打开** 进入。桌面和浏览器共用同一份记录。关闭服务会停止正在进行的回复，并使旧链接失效。

首次开启时，在 **会话账号** 中勾选账号列表里已授权的可见 OAuth 账号。每个账号使用独立的 ACP 实例和 `CODEX_HOME`，无需另开桌面窗口或再次登录。主账号保持不变。浏览器只能使用主程序已勾选的账号。列表沿用首页的置顶和排序，支持搜索昵称、邮箱、标签和套餐。搜索时全选或清空只影响匹配的账号。

开启服务时，主程序会检查待用账号的独立后台实例并读取模型列表。可以在 **Codex 多开** 查看运行状态和进程编号。实例退出后，点击模型菜单中的刷新按钮可重新连接。这个检查不会发送消息，也不会推进轮询。

点击右上角的账号名称，在 **账号与策略** 中选择发送方式。这里按首页顺序显示已选账号，沿用首页的套餐徽章、标签、置顶和当前账号标记。可以搜索显示名、标签或套餐。**当前** 指首页正在使用的账号，**下一条** 指下一条 ACP 消息将使用的账号。切换策略不会改变列表顺序。

- **顺序轮询** 是默认方式，每条消息按首页列表顺序使用下一个可用账号。
- **额度优先** 比较每个账号各时间窗口中最低的剩余比例，优先选择剩余比例最高的账号。
- **到期优先** 优先选择订阅最早到期的账号，跳过到期日未知的账号。
- **固定账号** 始终使用指定账号。移出该账号后需要手动重新选择。

自动模式跳过未勾选、授权异常、已知到期、额度耗尽或额度未知的账号。可在 **账号与策略** 中刷新额度。切换账号会带上最多 24 条已完成的对话文字，合计不超过 2.4 万字符。旧附件需要重新添加。失败的消息不会自动重发。

点击发送按钮旁的 **默认模型** 查看下一条消息所用账号的模型列表。选择随会话保存。若切换后的账号不支持所选模型，本次消息不会发送，请重新选模型或切回默认模型。

每条消息最多可添加 6 个附件，合计 12 MB。支持 PNG、JPEG、WebP 和 UTF-8 文本文件，含代码和 CSV，文本合计上限为 256 KB。发送消息和附件可能消耗额度。

使用 **ImageGen** 生成或编辑图片需要账号和模型都支持绘图。[Codex 0.178.0-alpha.5 的内置绘图工具](https://github.com/openai/codex/blob/rust-v0.178.0-alpha.5/codex-rs/core/src/tools/spec_plan.rs#L1016-L1050) 对 FREE 账号关闭。若发送前已知待用账号为 FREE，输入框会提示并保留草稿和附件。可以关闭 ImageGen，或在 **账号与策略 → 固定账号** 中选择支持绘图的账号。程序不会为绘图自动换号或重发。

实例、会话、附件和操作日志存放在 `~/.codex_switcher/acp-chat`，普通备份和恢复会跳过这个目录。取消勾选会保留本地数据。删除会话会清除该会话在此页面的记录、附件和关联日志，并请求仍可用的已选账号归档相应的 Codex 会话。操作日志也可单独删除。

### macOS / Windows 多开 Codex 桌面实例

进入“Codex 多开”菜单并新建实例，可设置 Codex Home、桌面数据目录、启动工作区和官方 App；数据路径留空时会自动生成在 `~/.codex_switcher/instances` 下。启动前会检查当前官方 App 是否支持独立桌面数据目录。永久删除多开实例时，应用会先停止该实例，再删除它的 Codex Home、Electron 桌面数据、托管目录、会话回收站、配置备份及可确认归属的手动会话备份；工作区、官方 App、系统默认实例和其他实例不会被删除。删除前会校验目录边界，拒绝清理共享目录或相互重叠的数据路径。

存在多个实例时，在账号列表执行切换与重启，以及在 OpenCodex 执行同步或恢复，都会先选择目标实例。会话管理可按实例切换查看与操作，复制会话时也能选择另一个目标实例并生成独立副本。设置页同样可以切换当前实例，查看和编辑该实例的 Codex 路径、`auth.json` 与 `config.toml`。

Windows 会自动查找商店或常见安装目录中的官方桌面程序，也可手动选择安装目录内的 `ChatGPT.exe` 或 `Codex.exe`（不是 CLI 程序）。每个实例独立设置启动环境和桌面数据目录，停止或重启只针对该实例的进程树。商店升级导致旧路径失效时会重新查找安装位置；启动前会检查客户端是否支持数据目录隔离。

Windows 商店版的系统默认实例如果直接启动时遇到“拒绝访问（os error 5）”，会自动通过已注册的商店应用入口重新打开，并等待确认桌面进程已启动。该回退仅适用于使用标准数据目录的系统默认实例；多开实例或自定义 `CODEX_HOME` 不会通过此入口打开，以免丢失独立启动环境或进入其他账号。

默认完整备份只包含官方默认实例的会话，并明确排除所有受管理的多开实例数据。多开实例只能在“会话管理”中切换到对应实例后手动备份。

## 本地数据与隐私

应用数据默认存放在 `~/.codex_switcher`，主要包括：

- 账号：`~/.codex_switcher/account/accounts.json`
- 会话：`~/.codex_switcher/session`
- 使用统计：`~/.codex_switcher/statistics`
- 设置：`~/.codex_switcher/data/settings.json`
- 备份：`~/.codex_switcher/backup`
- 主实例 OpenCodex Engine、管理状态与日志：`~/.codex_switcher/opencodex-manager`
- 主实例 OpenCodex 配置与服务数据：`~/.codex_switcher/.opencodex`

主实例 OpenCodex 使用上述固定目录，不读取外部 `OPENCODEX_HOME` 覆盖。多开实例的 OpenCodex 目录规则保持不变。旧版位于用户主目录的 `.opencodex` 和系统应用数据目录中的 `opencodex-manager` 不会自动迁移或删除；已有安装需要迁移数据后再使用新目录。

当前账号会写入本机 Codex 目录 `~/.codex`。账号导出文件可能包含认证信息，请妥善保管。

## 赞赏支持

感谢你愿意支持 Codex Switcher。赞赏会用于持续维护、功能开发、测试设备和打包分发成本。如果这个工具帮你节省了时间，欢迎选择下面任意方式支持项目。

<table>
  <tr>
    <th>支付宝</th>
    <th>微信</th>
    <th>Binance</th>
  </tr>
  <tr>
    <td align="center"><img src="doc/assets/sponsor/alipay.png" height="220" alt="支付宝赞赏码"></td>
    <td align="center"><img src="doc/assets/sponsor/wechat.png" height="220" alt="微信赞赏码"></td>
    <td align="center"><img src="doc/assets/sponsor/binance.jpg" height="220" alt="Binance 收款码"></td>
  </tr>
</table>

## 本地开发

### 环境要求

- Node.js 22
- Rust stable 工具链
- 当前平台对应的 [Tauri 2 系统依赖](https://v2.tauri.app/zh-cn/start/prerequisites/)

### 启动开发环境

```bash
npm ci
npm run opencodex:prepare
npm run tauri -- dev
```

### 检查与构建

```bash
npm run typecheck
npm run test:acp
npm run build
npm run tauri -- build
```

桌面端基于 Tauri 2、Vue 3、TypeScript、Rust、Arco Design 和 ECharts 构建。
