# QQ 音乐 Provider 插件

基于 QQ 音乐 Web 接口（musicu.fcg 模块化网关 + 老 fcgi）的 YinQiDao 插件，与网易云插件共享同一份 `yinqidao:music-plugin` WIT 契约——宿主对两者一视同仁，无任何 NetEase/QQ 写死的分支。

## 能力矩阵（与其他插件共存时的行为约定）

| 能力 | QQ音乐（本插件） | 与网易云同时启用时 |
|---|---|---|
| authentication | **QQ App 扫码**（ptqrshow/ptqrlogin/OAuth/QQLogin）与 Cookie 导入；QQ 音乐 App 扫码仍需 Host MQTT/WebSocket 支持 | 各自独立登录、独立账户、互不干扰 |
| search | Web 搜索 `client_search_cp`（无需登录）；不可用时回退 `SearchCgiService` | 搜索扇出同时发给所有健康来源，结果按 provider 去重合并 |
| streaming | `vkey.GetVkeyServer/CgiGetVkey`（游客 M500 / 登录 M800 / 绿钻 F000 探测） | 各曲目按其 `source.provider_id` 回源，不跨源解析 |
| lyrics | 老 fcgi LRC + 翻译（base64） | 曲目各自的来源提供歌词 |
| playlists | 创建/收藏列表 + “我喜欢”（dirid 201） | 侧栏「创建的歌单/收藏的歌单」混合展示，多来源时带来源标识 |
| media_collections | 歌单/专辑/歌手详情与曲目；歌手→专辑 | 通用入口；Album/Artist 无“我的列表”语义（返回空页） |
| recommendations | 猜你喜欢（匿名可用）/ 新歌速递 / 推荐歌单广场 | 发现页与首页推荐按路由优先级取源 |
| user_profile | 主页 fcg（昵称/头像/等级） | 设置页按插件分行展示 |
| like_sync | QQ `dirId=201` 专用 zzc+ag-1 加密写入，写后经 Host 完整读回验证 | 根据歌曲的源平台、源账号路由写入，不跨账号同步 |
| cloud_library / recognition / playback_events | **未声明** | 宿主不调用未实现的能力 |

**可以同时使用**：登录态、搜索、播放、歌单浏览/读取、推荐——全部多来源安全（每条数据自带 `source.provider_id`，写操作只回到来源路由）。
**不可以/暂不支持**：跨来源解析（QQ 歌目不会回退到网易云 vkey，反之亦然）；跨平台红心同步及 QQ 云盘读取。

QQ 收藏请求使用固定 HTTPS `u6.y.qq.com/cgi-bin/musics.fcg` 的 ag-1 加密通道，GCM 随机 nonce 来自安全随机源。没有明文回退；写结果必须逐层校验，Host 在成功响应后还会读回平台收藏确认。**当前无用户 QQ 账号进行现场写入，需实号验收接口兼容性**。

## 接口说明

- 网关：`POST https://u.y.qq.com/cgi-bin/musicu.fcg`，必须带 `Referer: https://y.qq.com/`（缺失 → code -1310）。
- 游客态 `comm.uin="0"、g_tk=5381`；登录态 `comm.uin=<uin>`、`comm.authst=<qm_keyst>` + Cookie（uin/qm_keyst/euin）；g_tk = hash33(qm_keyst, 5381)。
- 公开歌曲搜索优先使用 `c.y.qq.com/soso/fcgi-bin/client_search_cp`，不发送账号 Cookie。兼容回退保留原模块信封，`code 2001` 重试一次。
- HTTP 2xx 与响应 JSON 的业务码分别校验；QQ 音乐业务成功为 `code=0`。
- vkey 返回 HTTP CDN 前缀时，仅对已知 QQ 音乐域名使用 HTTPS；播放不降低 Host 的网络安全限制。
- 扫码会话未携带 `euin` 时，从当前账户创建的歌单查找 `dirid=201` 对应的 `tid` 来读取「我喜欢」。
- Cookie 约 3 天过期（社区经验）；失效表现为 `code 1000/104401/104400`，重新导入即可。
- 红心写入采用 `zzc` 签名 + `ag-1` AES-128-GCM，代码在 `src/crypto/ag1.rs`；签名与加密必须复用同一 JSON 字节序列。

参考资料：`L-1124/QQMusicApi`（接口形状）、`jixunmoe/qmweb-sign`（zzc/ag-1，MIT 许可，Copyright © 2024 Jixun Wu）、`Yyyangshenghao/simple-music`（2026-08~10 实号写入验证）。

## 构建

```powershell
cargo check --manifest-path plugins/qqmusic/Cargo.toml --locked
cargo test  --manifest-path plugins/qqmusic/Cargo.toml --locked
cargo check --manifest-path plugins/qqmusic/Cargo.toml --target wasm32-wasip2 --locked
# release 构建（CI 同款）
cargo build --manifest-path plugins/qqmusic/Cargo.toml --target wasm32-wasip2 --release --locked
```

构建产物：`plugins/qqmusic/target/wasm32-wasip2/release/yinqidao_qqmusic_plugin.wasm`。

`wasm32-wasip2` 目标通常直接生成 WebAssembly Component，无需再运行
`wasm-tools component new`。在「插件中心 → 导入插件」中直接选择该文件即可；
导入器从上级 `plugins/qqmusic/plugin.toml` 读取元数据，并临时将所选 WASM
规范化为清单中的 `provider.wasm`，不会修改构建输出或复制整个 `target/`。

手动打包时使用：

```text
io.yinqidao.qqmusic/
├── plugin.toml
└── provider.wasm
```

`plugin.toml` 复制自 `plugins/qqmusic/plugin.toml`，将编译产物复制并命名为
`provider.wasm`。注意 QQ 与网易云插件的 `plugin.toml`、WASM 不能混用。


## QQ 扫码与 QQ 音乐 App 扫码的协议边界

- **手机 QQ 扫码（本插件已接入源码）**：`ptqrshow` 返回 PNG 和 qrsig；`ptqrlogin` 轮询；扫码确认后通过 `check_sig → graph OAuth → QQLogin` 换取 QQ 音乐凭据。Host 使用官方 PNG 图片原样显示，手动停止 OAuth 302 自动跳转以提取 Set-Cookie，完成后复用 Cookie 登录的 Secret 持久化。
- **QQ 音乐 App 扫码（尚未启用）**：官方 `music.login.LoginServer/CreateQRCode` 返回 PNG 和 qrcodeID；`mu.y.qq.com/ws/handshake` 的 MQTT v5/WSS 推送 cookies 事件后，才能调用 `music.login.LoginServer/Login`。当前插件 Host 只提供 HTTP，不提供经过权限验证、隔离和生命周期管理的 MQTT/WebSocket 通道，不能伪装成普通 HTTP 轮询或把账号 Token 发送给第三方转发服务。需要在 Host 添加该通道后单独启用第二种认证方式。
- 所有二维码登录均为非公开逆向接口，需真实账号扫码验证；CI 检查只能证明构建、解析与本地测试通过。

## 手机号登录接入边界

目前发布的插件仍提供 QQ 扫码和 Cookie 导入，不宣告手机号登录。已核对 [QQMusicApi 手机号流程](https://github.com/L-1124/QQMusicApi/blob/e1a367d0b0cc8db5882df5efa4392668631e1fee/qqmusic_api/modules/login.py)及其[请求准备层](https://github.com/L-1124/QQMusicApi/blob/e1a367d0b0cc8db5882df5efa4392668631e1fee/qqmusic_api/core/executor.py)：发码与验证码授权都使用绑定设备的 Android 会话，而不是当前插件的 Web 会话。复制两个模块名或更换 User-Agent 不能证明接口可用。

可启用的实现应使用可核实的授权会话或受支持的授权回跳；保留平台的人机验证和频控，不生成替代验证结果。发码成功只进入待验码，只有平台返回有效凭据后才能创建账号。验收应覆盖旧插件、扫码、Cookie、短信失败/频控、手动验证与成功回调；测试数据不得含真实手机号、短信码或 Cookie。
