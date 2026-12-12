# 音栖岛 Android 开发包

- `packaging/android/`：Android Activity、Manifest、SAF 文件选择和 APK 构建。
- `crates/yinqidao-android-host/`：JNI、Activity 生命周期及 Android 音频上下文，使用根工作区的 Cargo.lock。
- `src/android/`：启动共用的音栖岛应用，设置和资源写入 Android 应用私有目录。
- 通用 GPUI 平台来自 BMCBL 主分支 `f745b6a7c5dda75daa66dcd37ae40456c7a3e1b1`，不复制 GPUI 实现。Activity 和 JNI 桥基于 BMCBL Android 分支 `5d41fe669` 的通用宿主代码，已去除启动器专用入口。

## Windows 构建

安装 SDK platform 36、build-tools 36.0.0、NDK r29、JDK 17、Python 3，以及下面的 Rust 交叉编译目标：

```powershell
rustup target add --toolchain 1.99.1 x86_64-linux-android aarch64-linux-android
./packaging/android/build.ps1 -Sdk $env:ANDROID_HOME -Ndk $env:ANDROID_NDK_HOME -Jdk $env:JAVA_HOME
```

默认生成 MuMu 可用的 x86_64 开发包；`-Abi arm64-v8a` 为真机。默认产物在
`target/android-apk`，签名用途仅为本地开发。不要将调试签名或 APK 放进 Git。

默认后端 OpenGL ES。冷启动时用 `adb shell am start -n io.yinqidao.app/.GpuiActivity --ez gpui_gles false`
可指定 Vulkan。以实际首页和日志中的呈现记录判断启动，不把 Activity 启动
当成渲染成功。「我的 → 本地歌曲 → 导入歌曲」支持从系统文件选择器主动选取音频；启动只读取已有歌库索引，不扫描目录。
文件管理器可用「音栖岛」打开授权的音频文档并直接播放，不写入歌库，临时副本在播放引用释放后清理。
不申请全盘文件权限，不支持 Android 后台媒体会话或通知控制。

## 插件开发

Android 与桌面复用同一个 WASI 组件宿主、权限模型和插件清单。要将网易云与
QQ 音乐预置在开发 APK，先把两个独立插件项目编译为 `wasm32-wasip2` 的
release 组件，分别复制产物为 `plugins/netease/provider.wasm` 和
`plugins/qqmusic/provider.wasm`，再设置 `YINQIDAO_REQUIRE_BUNDLED_PLUGINS=1`
打包。生成的 provider.wasm 不提交。未预置的包仍可通过系统文档选择器导入
现有插件包；安装后仍需用户授权联网，应用不代登录。

## 手机界面验收

- Android 11 及以上：系统状态栏保留时间、电量等图标，背景与应用标题栏共用主题底色。状态栏图标跟随应用深浅主题；挖孔避让和底部导航保留。

- 登录输入：音乐服务采用独立的登录方式页和表单；Cookie 直接粘贴后导入，网易云手机号表单可单独切换短信与密码，不逐项确认。Android 11（API 30）以上键盘只改变 GPUI 内容区域，不重建 GPU 绘图表面；当前输入项自动滚到键盘上方。

- 顶部主导航：居中显示「发现 / 我的」，两侧仅放设置和搜索。设置分类复用顶栏，不另叠一行。只有本地歌曲页有手动导入入口，首次引导也可主动选取文件。

- 竖屏：从底部播放条点歌曲名，默认进入封面，向左滑或点击顶部「歌词」切换；向右滑或点「封面」返回。歌词页先显示当前句，后续句从曲目信息下方向下渐次展开；两页共用进度与播放控制，不切换曲目。
- 播放页默认不因闲置隐藏进度与按钮；纯享由用户主动切换。各主页面使用同尺寸的迷你胶囊与细进度线，只有首页透明采样后景。
- 首页底部：OpenGL ES 下开启液态玻璃时，悬浮胶囊使用窗口内背景采样和液态玻璃高光。Vulkan 暂用主题色胶囊，不改变保存的玻璃设置，避免不兼容的显存分配造成黑屏。两种模式均保留曲目信息、播放/暂停、队列和底部细进度线；拖动进度在完整播放页。首页推荐和专辑横排用手势滑动，没有翻页箭头。Android 页面不常驻绘制桌面式拖拽滚动条，内容仍支持手势滚动。
- 系统返回：先关弹窗、队列或菜单；纯享时先恢复控件，再返回歌词子页、沉浸页与应用内历史。只有在首页且无历史时才回系统桌面。
- 按窗口实际可用的逻辑尺寸布局，不按物理分辨率缩放整页。竖屏保留封面/歌词分页；短窗口优先保留曲目信息与控制，宽横屏切到左侧封面和控制、右侧歌词。窗口尺寸、方向或显示密度改变时保留 Rust 播放器状态，仅更新绘图表面。
- MuMu 验收用例：约 400dp 与 600dp 竖屏、1600×900 横屏、播放内嵌 LRC、长句换行和当前句清晰；插件从系统文件选择器导入，确认按钮固定在底部，重启后仍识别。
- Android 包是开发签名。真机、屏幕挖孔/手势区、后台媒体通知、登录后搜索和在线串流分别验收，不由模拟器编译成功代替。
