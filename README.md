# APK Split Extractor

APK Split Extractor 0.3.1 是一款 Windows 和 Linux 桌面工具。通过 ADB 查看已授权 Android 设备的第三方应用，导出单个 APK 或包含基础 APK 和全部分包的归档。

## 使用

1. 安装 Android Platform Tools 并将 `adb` 加入 `PATH`。在手机上开启 USB 调试并允许电脑调试。扫描图标无需安装 Android SDK Build Tools 或手机端辅助应用。
2. 点击“扫描第三方应用”。多台设备在线时选择目标设备。Android 用户 ID 留空时使用设备当前用户，工作资料等其他用户可填写对应的数字 ID。
3. 列表显示包名、APK 路径、设备提供的版本号和后台加载的图标。可立即按包名或路径搜索，选择应用查看所有 APK 的路径、大小与合计。停止扫描会保留已列出的应用。
4. 选择输出目录。单个 APK 直接导出，多分包应用可选 APKS 或 XAPK。点击“导出应用”后暂停图标读取，导出结束后继续。
5. 文件保存到 `<输出目录>/<包名>_<时间戳>/`。同秒重复导出使用独立编号目录。界面会显示原始 APK 合计、成品大小和体积变化。扫描读取量只统计读取图标时接收的分段数据和传输校验信息，包含兼容重试，不包含导出文件。

## 压缩与原始分包

单包导出保留原始 APK 字节。多个 APK 会在本地打包，压缩等级只影响外层归档。

| 压缩等级 | 使用场景 |
| --- | --- |
| 不压缩 | 直接存储，打包耗时较短 |
| 快速 · 1 | 使用 Deflate 1 级，优先考虑速度 |
| 标准 · 6 | 默认使用 Deflate 6 级 |
| 最大 · 9 | 使用 Deflate 9 级，耗时可能更长 |

“保留原始 APK 分包”默认关闭。打包时需要同时容纳原始分包和成品的空间。完成后工具会重新打开归档，逐个对照原始 APK 字节并校验 XAPK 清单。确认无误并写入正式文件后，才会移除本次临时分包。开启保留选项时，原始文件保存在 `apk/`。校验失败会保留已提取的分包，`.part` 表示未完成的文件。历史导出不受影响。

- APKS 是包含当前设备原始 APK 的 ZIP，适用于能读取这种布局的分包安装器。没有 Google bundletool 所需的 `toc.pb` 或 `toc.json`。
- XAPK 附带 `manifest.json`，版本信息来自设备的 `dumpsys package`。仅导出 XAPK 时可额外使用本机已有的 `aapt` 补充清单信息。未安装时使用包名和设备版本信息。实际安装效果取决于安装器及目标设备的处理器架构、密度、语言等配置。

## 图标与扫描

- 自动选择当前 Android 用户时，程序在一次 ADB shell 会话内获取用户 ID 和应用列表。日志分别显示设备检测、列表查询、兼容重试、解析排序和列表可操作时间。用户查询时间以第一批输出到达为界估算。后台图标加载单独进行。
- 优先读取选中应用、可见行和搜索匹配项，最多同时处理两个应用。未命中缓存时检测二进制通道，使用 `adb exec-out` 和 `dd` 分段读取。字节校验未通过时使用 Base64 兼容传输，异常段重读一次，检查结束标记和解码后的精确长度。扫描结束后可重试失败项。
- 优先按启动图标的常用资源名读取图片。必要时使用内置的 Android 二进制 XML 和资源表解析器定位混淆路径、资源别名、密度分包和自适应图标的图层。支持 PNG、WebP、JPEG、GIF、SVG 和简单矢量路径。复杂矢量组合、缺失资源或无可用图标时显示占位图标。
- 每个应用的后台读取限时 45 秒，解码后分段数据上限 96 MiB，单张图标解压上限 1 MiB。图标缓存在应用缓存目录的 `presentations-v1` 中，按设备、用户、包名、安装路径、版本和图标解析版本校验。有效期最长 30 天，缺少版本号时为 1 天。启动和扫描结束时按 128 MiB 上限清理。清除缓存不会移除导出文件。

## 开发和测试

需要 Node.js 20 或更高版本、Rust 1.98 或更高版本的 stable 工具链和 Tauri 2 系统依赖。Ubuntu 开发环境可安装以下软件包。

```bash
sudo apt-get install -y libwebkit2gtk-4.1-dev libappindicator3-dev librsvg2-dev patchelf
```

```bash
npm ci
npm run dev
```

在项目根目录运行检查。

```bash
npm run typecheck
npm test
cargo fmt --manifest-path src-tauri/Cargo.toml -- --check
cargo check --manifest-path src-tauri/Cargo.toml --locked
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib
```

Linux 上另外提供 Android SDK 集成测试。设置 `ANDROID_HOME`，安装 Android 35 平台和带有 `aapt`、`aapt2` 的 Build Tools，确保本机可运行 `sh`、`dd` 和 `base64`。这些测试在本机读取 SDK 资源及编译临时资源 APK，无需连接手机。

```bash
cargo test --manifest-path src-tauri/Cargo.toml --locked --features sdk-tests --lib -- --nocapture
```

## 构建和发布

`npm run build` 生成便携可执行程序。

- Linux 使用 `src-tauri/target/release/apk-extract-gui`。
- Windows 使用 `src-tauri/target/release/apk-extract-gui.exe`。

`.github/workflows/build.yml` 在 main 分支推送和拉取请求时运行类型检查、前端与 Rust 测试并构建两个平台的便携程序。推送 `v*` 标签还会触发 GitHub Release 发布。


### 图标解析依赖

[asc-arsc、asc-axml 和 asc-query](https://github.com/Ylarod/asc-rs) 使用 [Apache License 2.0](LICENSE-APACHE-2.0.txt)，随程序编译和分发。
