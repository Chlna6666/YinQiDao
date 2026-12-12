# YinQiDao 网易云音乐插件

`io.yinqidao.netease` 是 YinQiDao 仓库内维护的 WebAssembly Component Model 参考 Provider。

## 已实现能力

- 扫码、手机号与 Cookie 导入登录、Host Secret 持久化与账号恢复；
- 歌曲搜索与 metadata resolve；
- LRC 歌词与翻译歌词合并；
- 封面 URL；
- 受 Host 网络权限约束的在线播放地址；
- 用户歌单、歌单分页曲目、创建歌单、添加/删除曲目；
- 网易云“我的音乐云盘” Cloud Library；
- “我喜欢的音乐” Liked Tracks；
- 喜欢/取消喜欢；
- NCM 容器流式解密模块（MP3/FLAC/M4A/WAV/Ogg 原格式输出，不转码）。

插件不会直接使用 WASI socket。所有网易云 HTTP 请求均经过 YinQiDao `host.http-request`，Cookie 仅通过 Host Secret API 保存和读取。

## 手机验证码登录

需要支持短信操作的宿主及新版插件。先确认中国大陆手机号，再手动点击「发送验证码」。发送操作不会提交密码或已输入验证码，也不会创建账号；服务端接受后仍须输入收到的验证码并单独登录。成功与否以网易云响应为准。

## NCM 解码边界

当前 `yinqidao:music-plugin@0.1.0` WIT 是音乐服务 Provider ABI，还没有通用本地音频 decoder export。因此 `src/decoder.rs` 是独立、可复用的 NCM 解密实现，不伪造一个 Host 无法调用的 capability。后续若 Host 增加统一 decoder ABI，可以直接把该模块接到新的字节流接口，不需要重新实现 NCM 算法。

## 构建

需要 Rust 1.95：

```bash
rustup target add wasm32-wasip2
cargo build --manifest-path plugins/netease/Cargo.toml --target wasm32-wasip2 --release
```

产物：

```text
plugins/netease/target/wasm32-wasip2/release/yinqidao_netease_plugin.wasm
```

安装时将其命名为 `provider.wasm`，与 `plugin.toml` 一起放进：

```text
<config>/plugins/io.yinqidao.netease/
├─ plugin.toml
└─ provider.wasm
```

仓库 CI 会为该独立 guest crate 生成锁文件、执行格式/检查/测试/Release Component 构建，并上传可安装插件包 artifact。仓库不会手工伪造 `Cargo.lock`。

## 登录接口维护参考

- [NeteaseCloudMusicApiEnhanced v4.42.0](https://github.com/NeteaseCloudMusicApiEnhanced/api-enhanced/releases/tag/v4.42.0) 的[发码模块](https://github.com/NeteaseCloudMusicApiEnhanced/api-enhanced/blob/36b89371d093e687a8dd6c7181368b080181ecce/module/captcha_sent.js)与本插件现有发码路径一致；其[手机号登录模块](https://github.com/NeteaseCloudMusicApiEnhanced/api-enhanced/blob/36b89371d093e687a8dd6c7181368b080181ecce/module/login_cellphone.js)使用不同的登录路径和请求参数。两者都是社区实现，不是官方稳定契约；未做真实账号对照前，不自动切换现有登录路径，也不重试密码或验证码。
- [QQMusicApi 的登录实现](https://github.com/L-1124/QQMusicApi/blob/e1a367d0b0cc8db5882df5efa4392668631e1fee/qqmusic_api/modules/login.py)区分发码、需人机验证、频控、授权和凭证续期。QQ 插件可参考这种状态划分，但应该由用户完成平台验证，不把社区接口当成官方保证，也不接入未经验证的密码代填。
- 跨平台宿主只负责表单与状态，服务端请求与响应兼容留在 provider.wasm。接口变动先更新插件，用离线响应样本覆盖成功、风控、频控和过期；不要把真实手机号、短信验证码、Cookie 打进测试日志。触发发码时不做自动重试。
