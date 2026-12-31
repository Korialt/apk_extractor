use crate::{command::Task, device::InstalledApp};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use std::{
    env,
    fs::{self, File},
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

const MAX_ICON: u64 = 1024 * 1024;
const MAX_RESOURCES: u64 = 64 * 1024 * 1024;
static TEMP_INDEX: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Presentation {
    pub label: Option<String>,
    pub icon_data_url: Option<String>,
}

pub fn aapt_path() -> Option<PathBuf> {
    let bin = if cfg!(windows) { "aapt.exe" } else { "aapt" };
    let mut sdks: Vec<PathBuf> = ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
        .iter()
        .filter_map(env::var_os)
        .map(PathBuf::from)
        .collect();
    if let Some(path) = env::var_os("PATH") {
        for dir in env::split_paths(&path).filter(|dir| dir.is_absolute()) {
            if dir.join(bin).is_file() {
                return Some(dir.join(bin));
            }
            if dir.ends_with("platform-tools") {
                if let Some(sdk) = dir.parent() {
                    sdks.push(sdk.to_owned());
                }
            }
        }
    }
    if let Some(home) = env::var_os("HOME") {
        sdks.push(PathBuf::from(&home).join("Android/Sdk"));
        sdks.push(PathBuf::from(home).join("Library/Android/sdk"));
    }
    if let Some(dir) = env::var_os("LOCALAPPDATA") {
        sdks.push(PathBuf::from(dir).join("Android/Sdk"));
    }
    for sdk in sdks.into_iter().filter(|p| p.is_absolute()) {
        let versions = sdk.join("build-tools");
        if !versions.is_dir() {
            continue;
        }
        let entries = match fs::read_dir(&versions) {
            Ok(entries) => entries,
            Err(e) => {
                eprintln!("无法枚举 SDK 工具目录：{e}");
                continue;
            }
        };
        let mut tools = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    eprintln!("无法读取 SDK 工具版本：{e}");
                    continue;
                }
            };
            let version = entry
                .file_name()
                .to_string_lossy()
                .split('.')
                .map(str::parse::<u32>)
                .collect::<Result<Vec<_>, _>>();
            let path = entry.path().join(bin);
            if let Ok(version) = version {
                if path.is_file() {
                    tools.push((version, path));
                }
            }
        }
        if let Some((_, path)) = tools.into_iter().max() {
            return Some(path);
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct AaptInfo {
    pub package_name: String,
    pub label: Option<String>,
    pub version_code: Option<String>,
    pub version_name: Option<String>,
    pub min_sdk_version: Option<String>,
    pub target_sdk_version: Option<String>,
    icon_resource: Option<String>,
}

pub fn aapt_info(task: &Task<'_>, tool: &Path, path: &Path) -> Result<AaptInfo, String> {
    let text = task.text(
        tool,
        &["dump", "badging", path.to_str().ok_or("APK 路径编码无效")?],
    )?;
    parse_aapt_badging(&text)
}

fn parse_aapt_badging(output: &str) -> Result<AaptInfo, String> {
    let package_line = line_starting_with(output, "package:");
    let package_name = quoted_value(package_line, "name").ok_or("aapt 输出缺少包名")?;

    let label = quoted_value(
        line_starting_with(output, "application-label:"),
        "application-label",
    )
    .or_else(|| quoted_value(line_starting_with(output, "application:"), "label"));

    Ok(AaptInfo {
        package_name,
        label,
        version_code: quoted_value(package_line, "versionCode"),
        version_name: quoted_value(package_line, "versionName"),
        min_sdk_version: quoted_value(line_starting_with(output, "sdkVersion:"), "sdkVersion"),
        target_sdk_version: quoted_value(
            line_starting_with(output, "targetSdkVersion:"),
            "targetSdkVersion",
        ),
        icon_resource: parse_aapt_icon_resource(output),
    })
}

fn parse_aapt_icon_resource(output: &str) -> Option<String> {
    let mut candidates = Vec::new();
    for line in output.lines() {
        if let Some(rest) = line.strip_prefix("application-icon-") {
            if let Some((density, value)) = rest.split_once(':') {
                if let Ok(density) = density.parse::<i32>() {
                    let resource = value.trim().trim_matches('\'').to_string();
                    if image_mime(&resource).is_some() {
                        candidates.push((density, resource));
                    }
                }
            }
        }
    }

    candidates.sort_by_key(|(density, _)| *density);
    candidates
        .pop()
        .map(|(_, resource)| resource)
        .or_else(|| quoted_value(line_starting_with(output, "application:"), "icon"))
}

fn quoted_value(line: &str, key: &str) -> Option<String> {
    for separator in ["='", ":'"] {
        let marker = format!("{}{}", key, separator);
        if let Some(start) = line.find(&marker) {
            let value_start = start + marker.len();
            let rest = &line[value_start..];
            let value_end = rest.find('\'')?;
            return Some(rest[..value_end].to_string());
        }
    }
    None
}

fn line_starting_with<'a>(text: &'a str, prefix: &str) -> &'a str {
    text.lines()
        .find(|line| line.starts_with(prefix))
        .unwrap_or("")
}

fn image_mime(path: &str) -> Option<&'static str> {
    let (_, ext) = path.rsplit_once('.')?;
    match ext.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "gif" => Some("image/gif"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "svg" => Some("image/svg+xml"),
        _ => None,
    }
}

fn looks_like_launcher_icon(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.contains("ic_launcher") || lower.contains("launcher") || lower.contains("icon")
}

fn icon_candidate_score(name: &str) -> (i32, i32) {
    let lower = name.to_lowercase();
    let token_score = if lower.contains("ic_launcher") {
        3
    } else if lower.contains("launcher") {
        2
    } else if lower.contains("icon") {
        1
    } else {
        0
    };

    let density_score = [
        ("xxxhdpi", 6),
        ("xxhdpi", 5),
        ("xhdpi", 4),
        ("hdpi", 3),
        ("mdpi", 2),
        ("nodpi", 1),
    ]
    .iter()
    .find_map(|(density, score)| lower.contains(density).then_some(*score))
    .unwrap_or(0);

    (token_score, density_score)
}

fn resource<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    name: &str,
    limit: u64,
) -> Result<Vec<u8>, String> {
    let file = archive
        .by_name(name)
        .map_err(|e| format!("无法定位 {name}：{e}"))?;
    let expected = file.size();
    if expected == 0 || expected > limit {
        return Err(format!("{name} 的资源大小无效或超过限制"));
    }
    let mut data = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut data)
        .map_err(|e| format!("读取 {name} 失败：{e}"))?;
    if data.len() as u64 != expected {
        return Err(format!("{name} 的资源长度不符"));
    }
    Ok(data)
}

fn read_label<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    task: &Task<'_>,
    tool: &Path,
    root: &Path,
) -> Result<AaptInfo, String> {
    fs::create_dir_all(root).map_err(|e| format!("创建分析目录失败：{e}"))?;
    let index = TEMP_INDEX.fetch_add(1, Ordering::Relaxed);
    let path = root.join(format!("analysis-{}-{index}.apk", std::process::id()));
    let file = File::create_new(&path).map_err(|e| format!("创建资源文件失败：{e}"))?;
    // aapt 只需要清单和资源表。分析文件不含程序代码，读取后立即释放。
    let result = (|| {
        let mut zip = ZipWriter::new(file);
        for (name, limit) in [
            ("AndroidManifest.xml", 8 * MAX_ICON),
            ("resources.arsc", MAX_RESOURCES),
        ] {
            if name == "resources.arsc" && archive.index_for_name(name).is_none() {
                continue;
            }
            let bytes = resource(archive, name, limit)?;
            zip.start_file(
                name,
                SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
            )
            .map_err(|e| e.to_string())?;
            zip.write_all(&bytes).map_err(|e| e.to_string())?;
        }
        drop(zip.finish().map_err(|e| e.to_string())?);
        aapt_info(task, tool, &path)
    })();
    fs::remove_file(&path).map_err(|e| format!("释放分析文件失败：{e}"))?;
    result
}

pub fn inspect<R: Read + Seek>(
    reader: R,
    app: &InstalledApp,
    task: &Task<'_>,
    tool: Option<&Path>,
    root: &Path,
) -> Result<(Presentation, Option<String>), String> {
    let mut archive = ZipArchive::new(reader).map_err(|e| format!("打开 APK 失败：{e}"))?;
    let (info, mut warning) = match tool
        .map(|tool| read_label(&mut archive, task, tool, root))
        .transpose()
    {
        Ok(info) => (info, None),
        Err(e) => {
            task.check()?;
            (None, Some(format!("名称读取失败：{e}")))
        }
    };
    if info
        .as_ref()
        .is_some_and(|i| i.package_name != app.package_name)
    {
        return Err("APK 包名已变化，请重新扫描。".into());
    }
    let named = info
        .as_ref()
        .and_then(|i| i.icon_resource.as_deref())
        .filter(|name| image_mime(name).is_some() && archive.index_for_name(name).is_some());
    let candidate = named.map(str::to_owned).or_else(|| {
        archive
            .file_names_raw()
            .filter_map(|s| std::str::from_utf8(s).ok())
            .filter(|name| {
                name.starts_with("res/")
                    && image_mime(name).is_some()
                    && looks_like_launcher_icon(name)
            })
            .max_by_key(|name| icon_candidate_score(name))
            .map(str::to_owned)
    });
    let mut icon_data_url = None;
    if let Some(name) = candidate {
        let mime = image_mime(&name).ok_or("不支持的图标类型")?;
        match resource(&mut archive, &name, MAX_ICON) {
            Ok(bytes) => {
                icon_data_url = Some(format!("data:{mime};base64,{}", STANDARD.encode(bytes)))
            }
            Err(e) => {
                task.check()?;
                warning = Some(match warning {
                    Some(note) => format!("{note}，{e}"),
                    None => e,
                });
            }
        }
    }
    let label = info
        .and_then(|i| i.label)
        .filter(|label| !label.trim().is_empty());
    Ok((
        Presentation {
            label,
            icon_data_url,
        },
        warning,
    ))
}
