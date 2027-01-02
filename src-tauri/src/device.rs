use crate::command::Task;
use serde::Serialize;
use std::{collections::HashSet, path::Path, time::Instant};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListTiming {
    user_ms: Option<u64>,
    packages_ms: u64,
    retry_ms: Option<u64>,
    parse_ms: u64,
}

#[derive(Clone, Serialize)]
pub struct Device {
    pub serial: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledApp {
    pub package_name: String,
    pub base_apk_path: String,
    // Android longVersionCode 可超出 JavaScript 安全整数范围，传输时保留十进制文本。
    pub version_code: Option<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Catalog {
    pub serial: String,
    pub user_id: u32,
    pub apps: Vec<InstalledApp>,
    pub has_versions: bool,
}

pub fn devices(task: &Task<'_>) -> Result<Vec<Device>, String> {
    let output = task.text(Path::new("adb"), &["devices"])?;
    let mut lines = output.lines();
    if !lines
        .next()
        .is_some_and(|line| line.starts_with("List of devices attached"))
    {
        return Err("无法识别 adb devices 输出。".into());
    }
    let mut devices = Vec::new();
    for line in lines.filter(|line| !line.trim().is_empty()) {
        let mut fields = line.split_whitespace();
        let serial = fields.next().ok_or("缺少设备序列号")?;
        let status = fields.next().ok_or("缺少设备状态")?;
        devices.push(Device {
            serial: serial.into(),
            status: status.into(),
        });
    }
    Ok(devices)
}

pub fn valid_package(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name.split('.').all(|s| {
            s.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
}

fn app_partition(path: &str) -> bool {
    path.starts_with("/data/app/") || path.starts_with("/mnt/expand/")
}

// 路径进入 Android shell 前只接受安装目录中的常规 APK 路径，保留安装目录的 Base64 字符。
fn validate_apk_path(path: &str) -> Result<(), String> {
    if !app_partition(path)
        || !path.ends_with(".apk")
        || path.len() > 4096
        || !path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-~=+".contains(&b))
        || path[1..].split('/').any(|s| matches!(s, "" | "." | ".."))
    {
        return Err("设备返回了无效的 APK 路径。".into());
    }
    Ok(())
}

pub fn parse_list(output: &str, with_versions: bool) -> Result<Vec<InstalledApp>, String> {
    let mut apps = Vec::new();
    let mut packages = HashSet::new();
    for line in output.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let value = line
            .strip_prefix("package:")
            .ok_or_else(|| format!("无法解析应用列表：{line}"))?;
        let (value, version_code) = if with_versions {
            let (entry, version) = value
                .rsplit_once(" versionCode:")
                .ok_or("应用列表缺少版本号")?;
            let version = version.parse::<u64>().map_err(|_| "设备返回的版本号无效")?;
            (entry, Some(version.to_string()))
        } else {
            (value, None)
        };
        let (path, name) = value.rsplit_once('=').ok_or("无法识别应用路径和包名")?;
        if !valid_package(name) || path.is_empty() {
            return Err("设备返回了无效的包名或路径。".into());
        }
        if !app_partition(path) {
            continue;
        }
        validate_apk_path(path)?;
        if !packages.insert(name) {
            return Err(format!("设备重复返回了应用 {name}"));
        }
        apps.push(InstalledApp {
            package_name: name.into(),
            base_apk_path: path.into(),
            version_code,
        });
    }
    apps.sort_unstable_by(|a, b| a.package_name.cmp(&b.package_name));
    Ok(apps)
}

fn query_packages(
    task: &Task<'_>,
    serial: &str,
    user: Option<u32>,
    versions: bool,
) -> Result<(String, std::time::Duration), String> {
    let flag = if versions { " --show-versioncode" } else { "" };
    // 同一次 shell 会话先输出用户 ID，再按该 ID 列包，省去一次 adb 进程和设备往返。
    let script = match user {
        Some(id) => format!("pm list packages -3 -f --user {id}{flag}"),
        None => format!(
            r#"u=$(am get-current-user) || exit 1
case "$u" in ''|*[!0-9]*) echo '无法获取 Android 当前用户，请指定用户 ID' >&2; exit 1;; esac
printf '%s\n' "$u"
pm list packages -3 -f --user "$u"{flag}"#
        ),
    };
    task.timed_shell(serial, &script)
}

pub fn split_user_list(text: &str) -> Result<(u32, &str), String> {
    let (id, list) = text.split_once('\n').ok_or("应用列表缺少用户 ID")?;
    let id = id
        .trim()
        .parse::<u32>()
        .map_err(|_| "无法识别 Android 用户 ID")?;
    Ok((id, list))
}

impl Catalog {
    pub fn scan(
        task: &Task<'_>,
        serial: String,
        user: Option<u32>,
    ) -> Result<(Self, ListTiming), String> {
        let start = Instant::now();
        let mut response = query_packages(task, &serial, user, true);
        let first_elapsed = start.elapsed();
        // 老版 pm 有的返回非零状态，有的在标准输出报告不支持的参数。
        let message = match &response {
            Ok((text, _)) => text,
            Err(error) => error,
        };
        let unsupported = message.contains("--show-versioncode") && {
            let lower = message.to_ascii_lowercase();
            lower.contains("unknown option") || lower.contains("unrecognized option")
        };
        let mut retry_ms = None;
        if unsupported {
            let retry = Instant::now();
            response = query_packages(task, &serial, user, false);
            retry_ms = Some(retry.elapsed().as_millis() as u64);
        }
        let (output, first) = response?;
        let parsing = Instant::now();
        let (user_id, text) = match user {
            Some(id) => (id, output.as_str()),
            None => split_user_list(&output)?,
        };
        let apps = parse_list(text, !unsupported)?;
        let user_ms = if user.is_none() && !unsupported {
            Some(first.as_millis() as u64)
        } else {
            None
        };
        let timing = ListTiming {
            user_ms,
            packages_ms: (first_elapsed.as_millis() as u64).saturating_sub(user_ms.unwrap_or(0)),
            retry_ms,
            parse_ms: parsing.elapsed().as_millis() as u64,
        };
        Ok((
            Self {
                serial,
                user_id,
                apps,
                has_versions: !unsupported,
            },
            timing,
        ))
    }

    pub fn app(&self, package: &str) -> Result<&InstalledApp, String> {
        self.apps
            .binary_search_by(|a| a.package_name.as_str().cmp(package))
            .map(|index| &self.apps[index])
            .map_err(|_| "请从当前设备的应用列表选择应用。".into())
    }

    pub fn paths(&self, task: &Task<'_>, package: &str) -> Result<Vec<String>, String> {
        let app = self.app(package)?;
        let out = task.adb(
            &self.serial,
            &[
                "shell",
                "pm",
                "path",
                "--user",
                &self.user_id.to_string(),
                package,
            ],
        )?;
        parse_paths(&out, &app.base_apk_path)
    }
}

pub fn parse_paths(output: &str, base: &str) -> Result<Vec<String>, String> {
    let mut paths = Vec::new();
    let mut names = HashSet::new();
    let parent = Path::new(base).parent();
    for line in output.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let path = line
            .strip_prefix("package:")
            .ok_or("无法识别 APK 路径输出")?;
        validate_apk_path(path)?;
        let name = path.rsplit('/').next().ok_or("APK 文件名无效")?;
        if Path::new(path).parent() != parent || !names.insert(name.to_ascii_lowercase()) {
            return Err("APK 路径已改变或有重复的文件名，请重新扫描。".into());
        }
        paths.push(path.to_owned());
    }
    let index = paths
        .iter()
        .position(|p| p == base)
        .ok_or("未找到扫描时的基础 APK，请重新扫描。")?;
    paths.swap(0, index);
    Ok(paths)
}

pub fn may_contain_icons(path: &str) -> bool {
    let Some(name) = path.rsplit('/').next() else {
        return false;
    };
    // 常规 config 分包中只查询密度或屏幕配置，避免读取 ABI、语言包和资产包。
    if let Some((_, config)) = name.split_once("config.") {
        return config.contains("dpi") || config.starts_with("screen");
    }
    !name.ends_with("_assets.apk")
}
