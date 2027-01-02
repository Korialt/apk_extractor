use crate::{
    command::Task,
    device::Catalog,
    remote,
    xapk::{aapt_info, aapt_path, AaptInfo},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportResult {
    output_file: String,
    package_dir: String,
    pulled_files: Vec<String>,
    remote_paths: Vec<String>,
    note: Option<String>,
    original_bytes: u64,
    output_bytes: u64,
}

#[derive(Debug, Clone)]
struct PackageInfo {
    package_name: String,
    version_code: Option<String>,
    version_name: Option<String>,
    min_sdk_version: Option<String>,
    target_sdk_version: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BundleFormat {
    Apks,
    Xapk,
}

impl BundleFormat {
    fn extension(&self) -> &'static str {
        match self {
            BundleFormat::Apks => "apks",
            BundleFormat::Xapk => "xapk",
        }
    }
}

fn reserve_dir(root: &Path, package: &str, timestamp: u64) -> Result<PathBuf, String> {
    fs::create_dir_all(root).map_err(|e| format!("创建输出目录失败：{e}"))?;
    for index in 0..1000 {
        let suffix = if index == 0 {
            String::new()
        } else {
            format!("-{index}")
        };
        let path = root.join(format!("{package}_{timestamp}{suffix}"));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("创建导出目录失败：{e}")),
        }
    }
    Err("无法分配新的导出目录".into())
}

fn verify_apk(path: &Path, expected: u64) -> Result<(), String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    if file.metadata().map_err(|e| e.to_string())?.len() != expected {
        return Err("APK 传输长度不符，请重新提取。".into());
    }
    let mut zip =
        ZipArchive::new(BufReader::new(file)).map_err(|e| format!("APK 文件不完整：{e}"))?;
    let manifest = zip
        .by_name("AndroidManifest.xml")
        .map_err(|e| format!("APK 缺少清单：{e}"))?;
    let size = manifest.size();
    if size == 0 || size > 8 * 1024 * 1024 {
        return Err("APK 清单大小无效".into());
    }
    let bytes =
        io::copy(&mut manifest.take(size + 1), &mut io::sink()).map_err(|e| e.to_string())?;
    if bytes != size {
        return Err("APK 清单不完整".into());
    }
    Ok(())
}

fn publish(part: &Path, output: &Path) -> Result<(), String> {
    if output.try_exists().map_err(|e| e.to_string())? {
        return Err(format!("目标已经存在：{}", output.display()));
    }
    fs::rename(part, output).map_err(|e| format!("完成导出文件失败：{e}"))
}

#[derive(Clone, Copy, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum Compression {
    Store,
    Fast,
    Standard,
    Maximum,
}

impl Compression {
    fn options(self) -> SimpleFileOptions {
        let level = match self {
            Self::Store => {
                return SimpleFileOptions::default().compression_method(CompressionMethod::Stored)
            }
            Self::Fast => 1,
            Self::Standard => 6,
            Self::Maximum => 9,
        };
        SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(level))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportOptions {
    output_dir: String,
    bundle_format: BundleFormat,
    compression: Compression,
    keep_splits: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub paths: Vec<String>,
    pub sizes: Vec<u64>,
    pub original_bytes: u64,
}

pub fn preview(catalog: &Catalog, package: &str) -> Result<Preview, String> {
    let task = Task::new(25);
    let paths = catalog.paths(&task, package)?;
    let sizes = remote::sizes(&task, &catalog.serial, &paths)?;
    let original_bytes = sizes.iter().sum();
    Ok(Preview {
        paths,
        sizes,
        original_bytes,
    })
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    message: String,
    completed: u64,
    total: u64,
}

type Notify<'a> = dyn Fn(Progress) -> Result<(), String> + 'a;

pub fn export(
    catalog: &Catalog,
    package: &str,
    options: ExportOptions,
    progress: &Notify<'_>,
) -> Result<ExportResult, String> {
    let ExportOptions {
        output_dir,
        bundle_format,
        compression,
        keep_splits,
    } = options;
    if output_dir.trim().is_empty() {
        return Err("请选择输出目录。".into());
    }
    // 点击导出时重新核对路径和大小，不能沿用预览时的安装状态。
    let Preview {
        paths: remote_paths,
        sizes,
        original_bytes,
    } = preview(catalog, package)?;
    let single = remote_paths.len() == 1;
    let root = std::path::absolute(output_dir).map_err(|e| format!("输出路径无效：{e}"))?;
    let dir = reserve_dir(&root, package, unix_timestamp_seconds()?)?;
    let apk_dir = if single { dir.clone() } else { dir.join("apk") };
    if !single {
        fs::create_dir(&apk_dir).map_err(|e| format!("创建 APK 目录失败：{e}"))?;
    }
    let mut files = Vec::new();
    let mut pulled = 0;
    for (index, (remote, &size)) in remote_paths.iter().zip(&sizes).enumerate() {
        let name = if single {
            format!("{package}.apk")
        } else {
            file_name_from_path(Path::new(remote))?
        };
        let dest = apk_dir.join(&name);
        let part = apk_dir.join(format!("{name}.part"));
        progress(Progress {
            message: format!("提取 {}/{} · {name}", index + 1, remote_paths.len()),
            completed: pulled,
            total: original_bytes,
        })?;
        Task::new(1800).adb(
            &catalog.serial,
            &["pull", remote, part.to_str().ok_or("输出路径编码无效")?],
        )?;
        verify_apk(&part, size)?;
        publish(&part, &dest)?;
        files.push(dest);
        pulled += size;
    }
    let mut note = None;
    let result = if single {
        note = Some("单 APK 应用已直接导出。".into());
        files[0].clone()
    } else {
        let dest = dir.join(format!("{package}.{}", bundle_format.extension()));
        let manifest = match bundle_format {
            BundleFormat::Apks => None,
            BundleFormat::Xapk => {
                let task = Task::new(30);
                let output =
                    task.adb(&catalog.serial, &["shell", "dumpsys", "package", package])?;
                let package_info = parse_dumpsys_package_info(package, &output);
                let info = match aapt_path() {
                    Some(tool) => match aapt_info(&task, &tool, &files[0]) {
                        Ok(info) if info.package_name == package => Some(info),
                        Ok(_) => return Err("基础 APK 包名已改变，请重新扫描。".into()),
                        Err(e) => {
                            note = Some(format!("使用设备信息生成清单，读取本地版本信息失败：{e}"));
                            None
                        }
                    },
                    None => None,
                };
                Some(xapk_manifest(
                    &files,
                    &package_info,
                    info.as_ref(),
                    original_bytes,
                )?)
            }
        };
        let archive = Archive {
            files: &files,
            sizes: &sizes,
            manifest: manifest.as_deref(),
            compression,
        };
        archive.save(&dest, progress)?;
        // 成品已经完整回读验证并发布。清理失败时仍然返回实际留存的路径。
        if !keep_splits {
            let (remaining, warnings) = remove_splits(&apk_dir, files);
            files = remaining;
            if !warnings.is_empty() {
                let mut messages: Vec<_> = note.into_iter().collect();
                messages.extend(warnings);
                note = Some(messages.join("，"));
            }
        }
        dest
    };
    let output_bytes = fs::metadata(&result)
        .map_err(|e| format!("读取成品大小失败：{e}"))?
        .len();
    Ok(ExportResult {
        output_file: result.to_string_lossy().into_owned(),
        package_dir: dir.to_string_lossy().into_owned(),
        pulled_files: files
            .into_iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect(),
        remote_paths,
        note,
        original_bytes,
        output_bytes,
    })
}

fn remove_splits(dir: &Path, files: Vec<PathBuf>) -> (Vec<PathBuf>, Vec<String>) {
    let mut warnings = Vec::new();
    let mut remaining = Vec::new();
    for path in files {
        if let Err(e) = fs::remove_file(&path) {
            warnings.push(format!("无法移除临时分包 {}：{e}", path.display()));
            remaining.push(path);
        }
    }
    if remaining.is_empty() {
        if let Err(e) = fs::remove_dir(dir) {
            warnings.push(format!("已保留分包目录：{e}"));
        }
    }
    (remaining, warnings)
}

fn xapk_manifest(
    files: &[PathBuf],
    package_info: &PackageInfo,
    aapt_info: Option<&AaptInfo>,
    total_size: u64,
) -> Result<Vec<u8>, String> {
    let apk_names = files
        .iter()
        .map(|path| file_name_from_path(path))
        .collect::<Result<Vec<_>, _>>()?;
    let base_apk = apk_names.first().ok_or("缺少已校验的基础 APK")?.clone();
    let split_apks = apk_names
        .iter()
        .filter(|name| *name != &base_apk)
        .cloned()
        .collect::<Vec<_>>();

    let manifest = json!({
        "xapk_version": 2,
        "package_name": package_info.package_name,
        "name": aapt_info.and_then(|info| info.label.clone()).unwrap_or_else(|| package_info.package_name.clone()),
        "version_code": prefer_option(aapt_info.and_then(|info| info.version_code.clone()), package_info.version_code.clone()),
        "version_name": prefer_option(aapt_info.and_then(|info| info.version_name.clone()), package_info.version_name.clone()),
        "min_sdk_version": prefer_option(aapt_info.and_then(|info| info.min_sdk_version.clone()), package_info.min_sdk_version.clone()),
        "target_sdk_version": prefer_option(aapt_info.and_then(|info| info.target_sdk_version.clone()), package_info.target_sdk_version.clone()),
        "total_size": total_size,
        "apk_file": base_apk,
        "split_apks": split_apks,
    });
    serde_json::to_vec_pretty(&manifest).map_err(|e| format!("生成 XAPK manifest 失败：{e}"))
}

struct Archive<'a> {
    files: &'a [PathBuf],
    sizes: &'a [u64],
    manifest: Option<&'a [u8]>,
    compression: Compression,
}

impl Archive<'_> {
    fn save(&self, dest: &Path, notify: &Notify<'_>) -> Result<(), String> {
        if self.files.len() < 2 || self.files.len() != self.sizes.len() || self.sizes.contains(&0) {
            return Err("分包数量或大小不正确".into());
        }
        let part = dest.with_added_extension("part");
        self.write(&part, notify)
            .map_err(|e| format!("打包失败，原始分包已保留：{e}"))?;
        self.verify(&part, notify)
            .map_err(|e| format!("归档校验失败，原始分包已保留：{e}"))?;
        publish(&part, dest)
    }

    fn write(&self, path: &Path, notify: &Notify<'_>) -> Result<(), String> {
        let file = File::create_new(path).map_err(|e| e.to_string())?;
        let mut zip = ZipWriter::new(BufWriter::new(file));
        let options = self.compression.options();
        if let Some(bytes) = self.manifest {
            zip.start_file("manifest.json", options)
                .map_err(|e| e.to_string())?;
            zip.write_all(bytes).map_err(|e| e.to_string())?;
        }
        let mut counter = Progress::start("正在打包", self.sizes, notify)?;
        let mut buffer = vec![0; 256 * 1024];
        for (file, &size) in self.files.iter().zip(self.sizes) {
            let mut source = File::open(file).map_err(|e| e.to_string())?;
            zip.start_file(
                file_name_from_path(file)?,
                options.large_file(size >= u32::MAX as u64),
            )
            .map_err(|e| e.to_string())?;
            let mut remaining = size;
            while remaining != 0 {
                let count = remaining.min(buffer.len() as u64) as usize;
                source
                    .read_exact(&mut buffer[..count])
                    .map_err(|e| e.to_string())?;
                zip.write_all(&buffer[..count]).map_err(|e| e.to_string())?;
                remaining -= count as u64;
                counter.advance(count, notify)?;
            }
            check_end(&mut source)?;
        }
        let mut writer = zip.finish().map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())?;
        writer.get_ref().sync_all().map_err(|e| e.to_string())
    }

    fn verify(&self, path: &Path, notify: &Notify<'_>) -> Result<(), String> {
        let file = File::open(path).map_err(|e| e.to_string())?;
        let mut zip = ZipArchive::new(BufReader::new(file)).map_err(|e| e.to_string())?;
        if zip.len() != self.files.len() + usize::from(self.manifest.is_some()) {
            return Err("归档中的文件数量不符".into());
        }
        if let Some(expected) = self.manifest {
            let mut entry = zip.by_name("manifest.json").map_err(|e| e.to_string())?;
            let mut buf = vec![0; expected.len()];
            entry.read_exact(&mut buf).map_err(|e| e.to_string())?;
            check_end(&mut entry)?;
            if buf != expected {
                return Err("清单内容不一致".into());
            }
        }
        let mut counter = Progress::start("正在校验", self.sizes, notify)?;
        let mut original = vec![0; 256 * 1024];
        let mut unpacked = vec![0; original.len()];
        for (file, &size) in self.files.iter().zip(self.sizes) {
            let name = file_name_from_path(file)?;
            let mut source = File::open(file).map_err(|e| e.to_string())?;
            let mut member = zip.by_name(&name).map_err(|e| e.to_string())?;
            if member.size() != size {
                return Err(format!("{name} 的大小不一致"));
            }
            let mut remaining = size;
            while remaining != 0 {
                let count = remaining.min(original.len() as u64) as usize;
                source
                    .read_exact(&mut original[..count])
                    .map_err(|e| e.to_string())?;
                member
                    .read_exact(&mut unpacked[..count])
                    .map_err(|e| e.to_string())?;
                if original[..count] != unpacked[..count] {
                    return Err(format!("{name} 的内容不一致"));
                }
                remaining -= count as u64;
                counter.advance(count, notify)?;
            }
            check_end(&mut source)?;
            check_end(&mut member)?;
        }
        Ok(())
    }
}

fn check_end(input: &mut impl Read) -> Result<(), String> {
    if input.read(&mut [0]).map_err(|e| e.to_string())? != 0 {
        return Err("文件超出预期大小".into());
    }
    Ok(())
}

impl Progress {
    fn start(message: &str, sizes: &[u64], notify: &Notify<'_>) -> Result<Self, String> {
        let progress = Self {
            message: message.into(),
            total: sizes.iter().sum(),
            completed: 0,
        };
        notify(progress.clone())?;
        Ok(progress)
    }

    fn advance(&mut self, bytes: usize, notify: &Notify<'_>) -> Result<(), String> {
        let previous = self.completed * 100 / self.total;
        self.completed += bytes as u64;
        if self.completed * 100 / self.total != previous {
            notify(self.clone())?;
        }
        Ok(())
    }
}

fn parse_dumpsys_package_info(package_name: &str, output: &str) -> PackageInfo {
    let mut version_code = None;
    let mut version_name = None;
    let mut min_sdk_version = None;
    let mut target_sdk_version = None;

    for line in output.lines() {
        let text = line.trim();
        if let Some(value) = text.strip_prefix("versionName=") {
            version_name = Some(value.trim().to_string());
        }
        for token in text.split_whitespace() {
            if let Some(value) = token.strip_prefix("versionCode=") {
                version_code = Some(value.to_string());
            } else if let Some(value) = token.strip_prefix("minSdk=") {
                min_sdk_version = Some(value.to_string());
            } else if let Some(value) = token.strip_prefix("targetSdk=") {
                target_sdk_version = Some(value.to_string());
            }
        }
    }

    PackageInfo {
        package_name: package_name.to_string(),
        version_code,
        version_name,
        min_sdk_version,
        target_sdk_version,
    }
}

fn file_name_from_path(path: &Path) -> Result<String, String> {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.to_string())
        .ok_or_else(|| format!("无法从路径解析文件名：{}", path.display()))
}

fn prefer_option(primary: Option<String>, secondary: Option<String>) -> Option<String> {
    primary.or(secondary)
}

fn unix_timestamp_seconds() -> Result<u64, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|err| format!("读取系统时间失败：{}", err))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::TestDir;

    #[test]
    fn export_options_match_desktop_requests() {
        let mut value = json!({
            "outputDir":"exports", "bundleFormat":"xapk", "compression":"standard", "keepSplits":false
        });
        let request: ExportOptions = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(request.compression, Compression::Standard);
        assert!(!request.keep_splits);
        assert!(matches!(request.bundle_format, BundleFormat::Xapk));
        value["compression"] = json!("invalid");
        assert!(serde_json::from_value::<ExportOptions>(value).is_err());
    }

    #[test]
    fn repeated_exports_preserve_earlier_files_and_reject_truncation() {
        let tmp = TestDir::new();
        let first = reserve_dir(&tmp.0, "org.example", 42).unwrap();
        let second = reserve_dir(&tmp.0, "org.example", 42).unwrap();
        assert_ne!(first, second);
        let part = first.join("base.apk.part");
        let dest = first.join("base.apk");
        fs::write(&part, b"short").unwrap();
        assert!(verify_apk(&part, 10).is_err());
        assert!(verify_apk(&part, 5).is_err());
        assert!(!dest.exists());
        fs::write(&dest, b"existing").unwrap();
        assert!(publish(&part, &dest).is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"existing");
    }

    #[test]
    fn all_levels_round_trip_and_cleanup_only_removes_current_splits() {
        use std::cell::RefCell;
        let tmp = TestDir::new();
        let dir = tmp.0.join("apk");
        fs::create_dir(&dir).unwrap();
        let files = [dir.join("base.apk"), dir.join("split.apk")];
        let sizes = [524288, 32768];
        for (file, &size) in files.iter().zip(&sizes) {
            fs::write(
                file,
                (0u8..=255).cycle().take(size as usize).collect::<Vec<_>>(),
            )
            .unwrap();
        }
        let progress = RefCell::new(Vec::new());
        let notify = |p: Progress| {
            progress.borrow_mut().push(p);
            Ok(())
        };
        for (compression, level) in [
            (Compression::Store, None),
            (Compression::Fast, Some(1)),
            (Compression::Standard, Some(6)),
            (Compression::Maximum, Some(9)),
        ] {
            let dest = tmp.0.join(format!("{compression:?}.apks"));
            let archive = Archive {
                files: &files,
                sizes: &sizes,
                compression,
                manifest: None,
            };
            assert_eq!(compression.options().get_compression_level(), level);
            archive.save(&dest, &notify).unwrap();
            let size = dest.metadata().unwrap().len();
            if level.is_some() {
                assert!(size < sizes[0]);
            } else {
                assert!(size > sizes.iter().sum::<u64>());
            }
            assert_eq!(
                progress.borrow().last().unwrap().completed,
                sizes.iter().sum::<u64>()
            );
            assert!(files.iter().all(|p| p.is_file()));
        }
        let keep = dir.join("other.apk");
        fs::write(&keep, b"keep").unwrap();
        let (left, warnings) = remove_splits(&dir, files.to_vec());
        assert!(left.is_empty());
        assert_eq!(warnings.len(), 1);
        assert_eq!(fs::read(&keep).unwrap(), b"keep");
        assert!(files.iter().all(|p| !p.exists()));
    }

    #[test]
    fn changed_contents_fail_archive_verification() {
        let tmp = TestDir::new();
        let files = [tmp.0.join("base.apk"), tmp.0.join("split.apk")];
        fs::write(&files[0], b"abc").unwrap();
        fs::write(&files[1], b"def").unwrap();
        let archive = Archive {
            files: &files,
            sizes: &[3, 3],
            compression: Compression::Standard,
            manifest: None,
        };
        let part = tmp.0.join("test.part");
        let events = std::cell::Cell::new(0);
        let notify = |_: Progress| {
            events.set(events.get() + 1);
            Ok(())
        };
        archive.write(&part, &notify).unwrap();
        fs::write(&files[1], b"DEF").unwrap();
        assert!(archive
            .verify(&part, &notify)
            .unwrap_err()
            .contains("不一致"));
        assert!(files.iter().all(|path| path.is_file()));
        assert!(events.get() > 0);
    }

    #[cfg(all(feature = "sdk-tests", unix))]
    #[test]
    fn adaptive_png_and_split_archives_round_trip() {
        let tmp = TestDir::new();
        let root = &tmp.0;
        let tool = crate::xapk::aapt_path().expect("需要 Android SDK Build Tools");
        let aapt2 = tool.with_file_name("aapt2");
        let platform = PathBuf::from(std::env::var_os("ANDROID_HOME").unwrap())
            .join("platforms/android-35/android.jar");
        let res = root.join("res");
        for folder in [
            "mipmap-mdpi",
            "mipmap-anydpi-v26",
            "drawable",
            "drawable-fr",
        ] {
            fs::create_dir_all(res.join(folder)).unwrap();
        }
        let icon = include_bytes!("../icons/32x32.png");
        fs::write(res.join("mipmap-mdpi/ic_launcher.png"), icon).unwrap();
        fs::write(
            res.join("drawable/fg.png"),
            include_bytes!("../icons/64x64.png"),
        )
        .unwrap();
        fs::write(res.join("drawable-fr/fg.png"), icon).unwrap();
        fs::write(res.join("mipmap-anydpi-v26/ic_launcher.xml"),
            r#"<adaptive-icon xmlns:android="http://schemas.android.com/apk/res/android"><background android:drawable="@android:color/white"/><foreground android:drawable="@drawable/fg"/></adaptive-icon>"#).unwrap();
        fs::write(root.join("AndroidManifest.xml"),
            r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="org.example.test" android:versionCode="7" android:versionName="1.2"><uses-sdk android:minSdkVersion="23" android:targetSdkVersion="35"/><application android:label="资源测试" android:icon="@mipmap/ic_launcher" android:hasCode="false"/></manifest>"#).unwrap();
        for args in [
            vec!["compile", "--dir", "res", "-o", "res.zip"],
            vec![
                "link",
                "-I",
                platform.to_str().unwrap(),
                "--manifest",
                "AndroidManifest.xml",
                "-o",
                "base.apk",
                "--split",
                "split_config.fr.apk:fr",
                "res.zip",
            ],
        ] {
            assert!(std::process::Command::new(&aapt2)
                .args(args)
                .current_dir(root)
                .status()
                .unwrap()
                .success());
        }
        let files = [root.join("base.apk"), root.join("split_config.fr.apk")];
        for path in &files {
            verify_apk(path, path.metadata().unwrap().len()).unwrap();
        }
        let task = Task::new(10);
        let app = crate::device::InstalledApp {
            package_name: "org.example.test".into(),
            base_apk_path: files[0].display().to_string(),
            version_code: Some("7".into()),
        };
        let data = crate::presentation::Icons::default()
            .inspect(File::open(&files[0]).unwrap(), &app.package_name, true)
            .unwrap()
            .unwrap();
        assert!(data
            .icon_data_url
            .unwrap()
            .starts_with("data:image/png;base64,"));
        let info = aapt_info(&task, &tool, &files[0]).unwrap();
        let package = PackageInfo {
            package_name: app.package_name,
            version_code: None,
            version_name: None,
            min_sdk_version: None,
            target_sdk_version: None,
        };
        let apks = root.join("app.apks");
        let xapk = root.join("app.xapk");
        let sizes = files.each_ref().map(|file| file.metadata().unwrap().len());
        let manifest = xapk_manifest(&files, &package, Some(&info), sizes.iter().sum()).unwrap();
        let log = std::cell::RefCell::new(Vec::new());
        let notify = |p: Progress| {
            log.borrow_mut().push(p);
            Ok(())
        };
        let archive = Archive {
            files: &files,
            sizes: &sizes,
            compression: Compression::Store,
            manifest: None,
        };
        archive.save(&apks, &notify).unwrap();
        Archive {
            manifest: Some(&manifest),
            compression: Compression::Standard,
            ..archive
        }
        .save(&xapk, &notify)
        .unwrap();
        assert!(log.borrow().iter().any(|p| p.completed == p.total));
        for path in [&apks, &xapk] {
            let mut zip = ZipArchive::new(File::open(path).unwrap()).unwrap();
            assert_eq!(zip.len(), if path == &apks { 2 } else { 3 });
            for file in &files {
                let mut member = zip.by_name(&file_name_from_path(file).unwrap()).unwrap();
                assert_eq!(
                    member.compression(),
                    if path == &apks {
                        CompressionMethod::Stored
                    } else {
                        CompressionMethod::Deflated
                    }
                );
                let mut bytes = Vec::new();
                member.read_to_end(&mut bytes).unwrap();
                assert_eq!(bytes, fs::read(file).unwrap());
            }
            if path == &xapk {
                let manifest: serde_json::Value =
                    serde_json::from_reader(zip.by_name("manifest.json").unwrap()).unwrap();
                assert_eq!(manifest["apk_file"], "base.apk");
                assert_eq!(manifest["split_apks"], json!(["split_config.fr.apk"]));
                assert_eq!(manifest["name"], "资源测试");
                assert_eq!(manifest["version_code"], "7");
                assert_eq!(manifest["version_name"], "1.2");
                assert_eq!(manifest["min_sdk_version"], "23");
                assert_eq!(manifest["target_sdk_version"], "35");
            }
        }
    }
}
