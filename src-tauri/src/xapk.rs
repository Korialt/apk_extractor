use crate::command::Task;
use std::{
    env, fs,
    path::{Path, PathBuf},
};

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
    })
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
