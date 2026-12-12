# YinQiDao WASM 插件包

YinQiDao 音乐服务插件使用 WebAssembly Component Model。当前仓库处于开发阶段，ABI 仍保持 `PLUGIN_ABI_VERSION = 1` / WIT `@0.1.0`；在首个稳定第三方 ABI 发布前允许直接修正 v1 设计，不人为制造 v2 兼容层。

运行时目标为 **Rust 1.95 + Wasmtime 48.0.1**。当前工作环境无法运行 Cargo，因此真正的 Wasmtime dependency、generated bindings 与 `Cargo.lock` 更新仍需在可运行 Rust 1.95 的环境完成。

## 安装目录

每个插件使用独立目录：

```text
<config>/plugins/<plugin-id>/
├─ plugin.toml
└─ provider.wasm
```

`<plugin-id>` 必须与 `plugin.toml` 中的 `id` 完全一致。Host 启动时只解析清单并校验 component 路径，不会为了扫描插件而立即实例化 WASM。

## 桌面版内置插件

发行工作流先构建本次提交的两个 WASI 插件，校验 ZIP 的 SHA-256 与清单后，再把组件编译进 Windows/Linux 的程序。Windows 便携版单独运行 EXE 不需要额外下载。开发者如需内置包，先按各插件目录的 Cargo 配置生成对应的 WASI 组件，再复制成各目录下的 `provider.wasm`，最后重新构建桌面程序；无包的普通源码构建仍可手动导入。设置环境变量 `YINQIDAO_REQUIRE_BUNDLED_PLUGINS=1` 可要求缺少组件时构建失败。

引导中的安装是可选的，只安装尚不存在的包，不覆盖现有版本或变更启用状态，不自动授权网络及播放行为，也不启动登录。已批准的权限保持不变；没有批准记录的新包默认无网络权限。内置插件的网络域名可经独立确认授权，登录仍需用户操作。

## plugin.toml v1

```toml
package_schema = 1
component = "provider.wasm"

id = "com.example.netease"
name = "NetEase Music Provider"
version = "0.1.0"
abi_version = 1
description = "Example music-service plugin"
homepage = "https://example.com"
network_domains = [
  "music.163.com",
  "interface.music.163.com",
]

[[providers]]
id = "netease"
display_name = "网易云音乐"
capabilities = [
  "authentication",
  "search",
  "metadata",
  "lyrics",
  "artwork",
  "streaming",
  "playlists",
  "cloud_library",
  "recommendations",
  "recognition",
  "user_profile",
  "like_sync",
  "playback_events",
]
auth_methods = ["qr_code", "cookie_import"]
```

`plugin.toml` 使用 Host 的 `snake_case` 枚举名称；WIT world 使用 Component Model 的 kebab-case 名称。

## 应用语言 / 插件 i18n

- Guest 可调用 WIT `host.interface-locale()` 获取当前有效界面语言的 BCP 47 标签（例如 `zh-CN` 或 `en`）。请在构造登录表单、提示、可见错误等界面文本时读取，不要缓存至组件全生命周期；切换语言后，当前实例下次调用立即得到新语言。不要用它猜测音源语言、请求区域或用户位置。
- 新 Host 可加载未导入该函数的旧 WASM；导入该函数的新 WASM 需要带有此接口的新 Host。已有 ABI 的其他函数、Provider ID、表单字段 key 和音质 profile ID 不变。
- 安装包可在 `plugin.toml` 中为每个语言声明可选的名称、介绍、Provider 显示名及音质文案。Host 按精确标签、父语言、原始清单文本逐字段回退。未提供翻译的任一文案正常可用，无需重建 WASM。用户数据和平台返回的曲目、账号及歌单名称不翻译。

```toml
[localizations.en]
name = "Example Music"
description = "Example music service"

[localizations.en.providers.example]
display_name = "Example Music"

[localizations.en.providers.example.quality_labels]
lossless = "Lossless"
```

其中 `example` / `lossless` 引用同一清单内已声明的 Provider ID 和音质档位 ID。

## 可选账号详情

插件可使用 `music-plugin-with-account-details` world 导出 `get-account-details`。原有
`music-plugin` 和 `get-user-profile` 保持不变；旧插件仍能显示基础资料。Host 仅在
用户打开某个已认证账号的资料时按原账号作用域调用，不因查看资料变更默认账号或授权。

返回值的会员部分可缺省（平台未提供或请求失败），不能当作非会员。账号等级来自
原有 `user-profile.level`，与会员等级无关。会员到期日使用 `YYYY-MM-DD`。

## Provider 显式路由

一个 component 可以同时实现多个 Provider，例如同一个插件同时暴露 `netease` 与 `qqmusic`。因此开发期 v1 已直接修正为所有 Provider operation 显式携带 `provider-id`：

```text
search(provider-id, account-id?, ...)
logout(provider-id, account-id)
recommendations(provider-id, account-id, ...)
recognize(provider-id, account-id?, ...)
```

这保证匿名搜索、多账号登录、跨平台推荐以及不同 Provider 使用相同 account id 时都没有歧义。不存在隐式“当前平台”。

Host HTTP request 同样携带 `provider-id` 与可选 `account-id`。`plugin-id` 不由 guest 传入，而是在 Host 实例化 component 时绑定到 Store context，guest 无法冒充另一个插件。

## 当前 Host 校验

启动扫描拒绝以下包：

- `package_schema` 与 Host 不兼容；
- `abi_version` 与 `PLUGIN_ABI_VERSION` 不兼容；
- 插件目录名与 manifest `id` 不一致；
- 空 provider、重复 provider id、重复 capability/auth method；
- 声明登录方式但没有 `authentication` capability；
- `component` 是绝对路径、包含 `..`、不是 `.wasm`，或通过软链接逃逸插件目录；
- `network_domains` 携带 URL scheme、path、port、空白字符或非法 host label；
- 同一个插件 id 被多个目录重复声明。

Host HTTP executor 还会在 DNS 后过滤 loopback/private/link-local/documentation/benchmark/NAT64/Teredo/6to4 等特殊地址，并将已验证地址 pin 到请求；redirect 每一跳重新执行权限与 DNS 校验。

## 权限索引

Host 在配置目录保存：

```text
<config>/plugin-permissions.json
```

该文件保存用户明确授予的非 Secret 权限，例如网络域名和是否允许向对应平台回传播放行为。授权范围只能等于或小于 `plugin.toml` 的声明范围。该文件不保存 Cookie、token 或其他登录秘密。

## 账号索引

Host 在配置目录保存：

```text
<config>/plugin-accounts.json
```

该文件只保存账号的非敏感路由元数据，例如 plugin/provider/account id、display name、capability、priority、provider 内默认账号以及历史状态。

**Cookie、access token、refresh token、device secret 不允许进入该文件。**

同一个 Provider 可以保存多个账号，但 Host 会保证同一个 `plugin_id + provider_id` 最多只有一个 `is_default = true`。其他账号继续存在并参与 fan-out，不需要全局切换音乐平台。

## 跨进程会话恢复

账号索引中的 `Authenticated` 只描述上一进程最后一次确认的状态，不能作为新进程的登录凭据。

```text
plugin-accounts.json
        ↓
PluginSessionCoordinator
        ↓
PendingValidation
        ↓ Secret/session refresh 成功
Authenticated → PluginServiceRouter 可路由
        ↓ 失败
Expired → built-in/local fallback
```

用户明确 `LoggedOut` 的账号不会自动重试。fresh login 在当前进程拿到有效 session 后可以立即注册为 `Authenticated`。

## Secret namespace

WIT import 使用显式 scope：

```text
secret-scope {
    provider-id,
    account-id?,
}
```

Host 注入 `plugin-id`，最终 namespace 为：

```text
plugin-id / provider-id / provider-scope / key
plugin-id / provider-id / account-scope(account-id) / key
```

Provider scope 用于账号尚未确定的 QR/OAuth/device challenge 临时凭据；Account scope 用于 refresh token、cookie 等长期账号凭据。底层 `SecretSlot` 使用开发期 v1 的长度前缀编码和显式 scope tag，Provider scope 与任意 account id 不会碰撞。

`MemorySecretStore` 只用于 Host wiring/test；真实跨进程登录必须使用 OS credential store 或经过认证的 Host 加密 Secret Store。

## Runtime Host services

`PluginHostServices` 是未来 Wasmtime generated bindings 的安全 façade：

```text
Wasmtime Store<PluginStoreContext>
        ↓
PluginHostServices
  ├─ PluginHttpExecutor
  ├─ PluginPermissionState
  ├─ PluginSecretStore
  └─ per-plugin/provider call budget + circuit breaker
```

调用 permit 在 guest export 前获取；成功清零连续失败，错误/timeout/cancel/panic 路径计入失败。超过阈值只熔断对应 plugin/provider route，不影响播放器、其他 Provider 或其他插件。

## ABI

WIT world：

```text
plugins/wit/yinqidao-plugin.wit
```

当前开发期 WIT package：

```text
yinqidao:music-plugin@0.1.0
```

设计说明：`docs/PLUGIN_SYSTEM.md`

项目实施顺序：`docs/PROJECT_PLAN.md`

### Android 网络与 Clash Fake-IP

插件的 HTTPS 域名仍需通过清单和用户授权。若 Android 系统 DNS 仅返回
198.18.0.0/15 的 Fake-IP，宿主会向阿里公共 DNS 的 HTTPS 接口重新查询这个已获授权的域名。
只发送域名，不发送 Cookie、账号、请求路径或正文。解析结果仍须通过公网地址过滤，
HTTPS 仍校验原始域名，重定向仍需重新授权；不会连接 Fake-IP 或内网地址。
该兼容路径不更改系统代理或 VPN 设置。
