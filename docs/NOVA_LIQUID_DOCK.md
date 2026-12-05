# 悬浮播放条：Nova 真实背景折射的本地构建

仅主窗口的悬浮播放条启用透镜；沉浸舞台回到原来的控件和设置，桌面歌词仍使用原生方案。

- Nova 的 backdrop compositor 采样此窗口已画好的列表和侧栏。WGSL 内用圆角矩形 SDF 的法线和 C2 五次曲线移动采样坐标，不把位移存成 8-bit 纹理，也不读取桌面。
- 0 px 表示不跑 Gaussian kernel，不关闭透镜；非零时使用现有 Nova 的半分辨率 Gaussian 过滤路径。后续绘制的字、图标和进度条不会被透镜扭曲。
- 指针跟踪和按压响应是阻尼弹簧；收敛后不再主动请求帧，不占用任何鼠标事件。

## 这台 Windows 上的默认构建

本机项目的 `.cargo/config.toml` 已配置相对路径，指向仓库旁边独立的补丁 GPUI 工作树。直接在项目目录运行 `cargo build` 或 `cargo run`，用的就是带折射的 `target/debug/yin_qi_dao.exe`。不需要脚本，也不需要 `-liquid.exe`。不要删除或移动补丁工作树；不要把本机的 Cargo 覆盖配置及其生成的本机锁文件一起提交到共享分支。

## 未配置补丁工作树的检出

当前公共 GPUI pin 尚未包含透镜 API。普通 `cargo build --locked` 保留可编译的降级样式。本地折射版使用独立 worktree（不会修改 BMCBL 当前分支或 Cargo 的 Git 缓存）和此仓库的 `patches/gpui-nova-liquid-backdrop.patch`。PowerShell：

```powershell
git -C "<BMCBL checkout>" worktree add --detach "<separate checkout outside YinQiDao>" 565afb556b1ba42f6753c460ad67dca84895c117
pwsh -File ./scripts/build-nova-liquid.ps1 -GpuiSource "<separate checkout outside YinQiDao>" -Offline
```

构建时不要同时在同一 YinQiDao 工作目录运行 IDE 的 Cargo 检查。脚本临时改用本地 Cargo overlay，恢复原锁文件，并生成 `target/debug/yin_qi_dao.exe`。若依赖尚未缓存，可去掉 `-Offline`。

验证：在单独预览用户配置里，用 `--player-chrome-preview=glass-clear` 和 `blur-clear` 比较零模糊时的背景。分别移动指针到左右边缘、按下并释放，观察上下高光和边缘弯曲；应用内容和操作区不应移动。再用 `--player-chrome-preview=stage-glass` 打开恢复后的沉浸舞台，玻璃开关不得改变舞台控件。实际 GPU 性能、200% DPI 和非 Windows 后端需单独验证。
