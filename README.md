# APK Split Extractor

APK Split Extractor 0.3.0 是一款 Windows 和 Linux 桌面工具，使用 Tauri 2、React、TypeScript 和 Rust。通过 ADB 列出已授权 Android 设备的第三方应用，导出单个 APK 或包含基础 APK 和全部分包的归档。

## 使用

1. 在电脑上安装 Android Platform Tools，把 `adb` 加入 `PATH`。在手机上打开 USB 调试并允许这台电脑调试。
2. 点击“扫描第三方应用”。多台设备在线时选择目标设备。Android 用户 ID 留空时使用设备当前用户，工作资料等其他用户可填写对应的数字 ID。
3. 列表出现后即可搜索包名、路径和已加载的应用名称。选择应用会查询当前用户的所有 APK 路径。名称和图标在后台补全，停止扫描会保留已列出的应用。
4. 选择输出目录。单个 APK 直接导出，多分包应用可选 APKS 或 XAPK。点击“导出应用”，后台信息读取会在导出期间暂停。
5. 结果位于 `<输出目录>/<包名>_<时间戳>/`。同秒重复导出使用独立的编号目录。单包保存为 `<包名>.apk`，多包保留 `apk/` 中的原始文件与最终归档。以 `.part` 结尾的文件尚未完成校验或写入。

## 名称、图标和缓存

工具会查找 `PATH`、`ANDROID_HOME`、`ANDROID_SDK_ROOT`、`platform-tools` 同级的 `build-tools` 和系统常见 SDK 目录中的 `aapt`。若 SDK 装在其他位置，可在启动工具前设置 `ANDROID_HOME` 或把对应的 Build Tools 加入 `PATH`。

- 列表查询使用同一个 Android 用户，只展示第三方应用。设备不支持 `--show-versioncode` 时，程序会记录提示。
- 最多同时读取两个应用，优先处理选中应用、可见应用和搜索结果。扫描时用设备的 `stat`、`dd` 和二进制 ADB shell 读取 ZIP 目录及所需的文件片段。整包提取使用 `adb pull`。
- 安装了 `aapt` 时，程序从 Android 清单和资源表识别默认名称与图标路径。缺少 `aapt` 时显示包名，并查找常见启动图标。自适应图标会尝试使用现有位图，仅有 XML、图标在其他分包或无合适图片时显示占位图标。
- 每个应用的后台读取限时 45 秒，累计读取上限 96 MiB，图标解压上限 1 MiB。失败时可查看日志，扫描结束后可重试失败项。设备不允许分段读取时仍可选择应用并尝试导出。
- 名称与图标保存在应用缓存目录的 `presentations-v1` 中。按设备、用户、包名、安装路径、版本号和解析工具路径校验。有效期最长 30 天，无版本号时为 1 天。启动和扫描结束时维护 128 MiB 的缓存上限。“清除缓存”只清理当前格式的名称与图标摘要，保留导出文件和旧版本的 APK 缓存。

## 归档格式

- APKS 是包含所选设备上原始 APK 文件的 ZIP，适用于能读取这种布局的分包安装器。没有 Google bundletool 所需的 `toc.pb` 或 `toc.json`。
- XAPK 附带 `manifest.json`，应用名和版本信息来自 `aapt` 以及设备的 `dumpsys package`。具体安装器兼容性取决于其支持的清单格式。
- 归档使用 ZIP 存储模式，减少再次压缩 APK 的 CPU 开销，文件可能比二次压缩结果更大。导出的是当前设备已安装的分包，其他处理器架构、屏幕密度或语言可能需要不同的分包。

## 开发和测试

需要 Node.js 20 或更高版本、Rust stable 工具链和 Tauri 2 系统依赖。Ubuntu 开发环境可安装以下软件包。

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

Linux 上另外提供 Android SDK 集成测试。设置 `ANDROID_HOME`，安装 Android 35 平台和带有 `aapt`、`aapt2` 的 Build Tools，确保本机可运行 `dd`。这些测试在本机读取 SDK 资源及编译临时资源 APK，无需连接手机。

```bash
cargo test --manifest-path src-tauri/Cargo.toml --locked --features sdk-tests --lib -- --nocapture
```

## 构建和发布

`npm run build` 生成便携可执行程序。

- Linux 使用 `src-tauri/target/release/apk-extract-gui`。
- Windows 使用 `src-tauri/target/release/apk-extract-gui.exe`。

`.github/workflows/build.yml` 在 main 分支推送和拉取请求时运行类型检查、前端与 Rust 测试并构建两个平台的便携程序。推送 `v*` 标签还会触发 GitHub Release 发布。
