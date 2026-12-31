use super::*;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use std::{
    fs::{self, File},
    io::{Cursor, Read, Seek, SeekFrom, Write},
    sync::atomic::AtomicU64,
};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

static NEXT: AtomicU64 = AtomicU64::new(0);
pub struct TestDir(pub PathBuf);
impl TestDir {
    pub fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "apk-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for TestDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn catalog() -> Catalog {
    Catalog {
        serial: "usb".to_string(),
        user_id: 10,
        has_versions: true,
        apps: device::parse_list(
            "package:/data/app/~~a==/org.example-a==/base.apk=org.example versionCode:17",
            true,
        )
        .unwrap(),
    }
}

#[test]
fn package_list_handles_padding_versions_empty_and_external_storage() {
    let list = device::parse_list(
        concat!(
            "package:/mnt/expand/vol/app/~~a==/b-c==/base.apk=xyz.demo versionCode:9007199254740993\r\n",
            "package:/system/app/Example/base.apk=xyz.system versionCode:4\n",
            "package:/data/app/user/base.apk=org.demo versionCode:1\n",
        ),
        true,
    )
    .unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].package_name, "org.demo");
    assert_eq!(
        list[1].base_apk_path,
        "/mnt/expand/vol/app/~~a==/b-c==/base.apk"
    );
    assert_eq!(list[1].version_code.as_deref(), Some("9007199254740993"));
    assert!(device::parse_list("", true).unwrap().is_empty());
    let old = "package:/data/app/~~a==/b==/base.apk=org.demo";
    assert_eq!(
        device::parse_list(old, false).unwrap()[0].version_code,
        None
    );
    assert!(device::parse_list(old, true).is_err());
    assert!(device::parse_list("Failure [unknown user]", false).is_err());
    assert!(device::parse_list("package:/data/app/../base.apk=org.demo", false).is_err());
    assert!(device::parse_list("package:/data/app/test/base.apk=org.bad name", false).is_err());
}

#[test]
fn paths_must_include_the_selected_base_and_unique_siblings() {
    let base = "/data/app/example/base.apk";
    let split = "/data/app/example/split_config.arm64_v8a.apk";
    assert_eq!(
        device::parse_paths(&format!("package:{split}\npackage:{base}"), base).unwrap(),
        [base, split]
    );
    assert!(device::parse_paths(&format!("package:{split}"), base).is_err());
    assert!(device::parse_paths(&format!("package:{base}\npackage:{base}"), base).is_err());
    assert!(device::parse_paths(
        &format!("package:{base}\npackage:/data/app/other/config.apk"),
        base
    )
    .is_err());
    assert!(catalog().app("org.other").is_err());
}

#[test]
fn cache_matches_exact_user_device_version_path_and_tool() {
    let dir = TestDir::new();
    let root = &dir.0;
    let source = catalog();
    let key = |c: &Catalog| cache::Key::new(c, &c.apps[0], None);
    let data = Presentation {
        label: Some("测试".into()),
        icon_data_url: None,
    };
    key(&source).write(root, &data).unwrap();
    assert_eq!(key(&source).read(root).unwrap().as_ref(), Some(&data));
    let mut changed = source.clone();
    changed.user_id = 0;
    assert!(key(&changed).read(root).unwrap().is_none());
    changed = source.clone();
    changed.serial = "other".into();
    assert!(key(&changed).read(root).unwrap().is_none());
    changed = source.clone();
    changed.apps[0].version_code = Some("18".into());
    assert!(key(&changed).read(root).unwrap().is_none());
    changed = source.clone();
    changed.apps[0].base_apk_path = "/data/app/new/base.apk".into();
    assert!(key(&changed).read(root).unwrap().is_none());
    assert!(
        cache::Key::new(&source, &source.apps[0], Some(Path::new("aapt")))
            .read(root)
            .unwrap()
            .is_none()
    );
    key(&changed).write(root, &data).unwrap();
    assert!(key(&source).read(root).unwrap().is_none());
    fs::write(root.join("other.json"), b"{}").unwrap();
    assert!(cache::maintain(root, false).unwrap() > 0);
    assert_eq!(cache::maintain(root, true).unwrap(), 0);
    assert!(root.join("other.json").is_file());
}

#[test]
fn expired_and_invalid_cache_entries_are_not_hits() {
    let dir = TestDir::new();
    let c = catalog();
    let key = cache::Key::new(&c, &c.apps[0], None);
    key.write(
        &dir.0,
        &Presentation {
            label: None,
            icon_data_url: None,
        },
    )
    .unwrap();
    let path = fs::read_dir(&dir.0)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["updated_at"] = 0.into();
    fs::write(&path, record.to_string()).unwrap();
    assert!(key.read(&dir.0).unwrap().is_none());
    fs::write(path, b"{").unwrap();
    assert!(key.read(&dir.0).is_err());
}

const ICON: &[u8] = include_bytes!("../icons/32x32.png");

// 用项目 PNG 和确定长度的存储条目构造 ZIP，检验读图时不会传输中间无关资产。
fn resources(icon: &[u8]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    zip.start_file("res/mipmap-hdpi/ic_launcher.png", options)
        .unwrap();
    zip.write_all(icon).unwrap();
    zip.start_file("assets/large.bin", options).unwrap();
    zip.write_all(&vec![0; 8 * 1024 * 1024]).unwrap();
    zip.finish().unwrap().into_inner()
}

#[test]
fn sparse_reads_are_binary_exact_cached_and_skip_unrelated_entries() {
    let dir = TestDir::new();
    let path = dir.0.join("resources.zip");
    let bytes = resources(ICON);
    fs::write(&path, &bytes).unwrap();
    let mut file = File::open(path).unwrap();
    let mut reader = remote::ApkReader::new(bytes.len() as u64, |offset, length| {
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| e.to_string())?;
        let mut buffer = vec![0; length];
        file.read_exact(&mut buffer).map_err(|e| e.to_string())?;
        Ok(buffer)
    });
    let (data, warn) =
        presentation::inspect(&mut reader, &catalog().apps[0], &Task::new(3), None, &dir.0)
            .unwrap();
    assert!(warn.is_none());
    assert_eq!(
        data.icon_data_url,
        Some(format!("data:image/png;base64,{}", STANDARD.encode(ICON)))
    );
    let reads = reader.transferred;
    assert!(reads < 1024 * 1024, "读取了 {reads} 字节");
    reader.rewind().unwrap();
    let mut first = [0; 32];
    reader.read_exact(&mut first).unwrap();
    assert_eq!(first, bytes[..32]);
    assert_eq!(reader.transferred, reads);
    assert!(reader.seek(SeekFrom::Current(-33)).is_err());
}

#[test]
fn oversized_icons_produce_warning_and_no_data_url() {
    let dir = TestDir::new();
    let bytes = resources(&vec![0; 1024 * 1024 + 1]);
    let (data, warning) = presentation::inspect(
        Cursor::new(bytes),
        &catalog().apps[0],
        &Task::new(3),
        None,
        &dir.0,
    )
    .unwrap();
    assert!(warning.is_some());
    assert!(data.icon_data_url.is_none());
}

#[cfg(unix)]
#[test]
fn cancellation_and_timeout_reap_running_processes() {
    let stop = AtomicBool::new(false);
    let start = std::time::Instant::now();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            stop.store(true, Ordering::Release);
        });
        let result = Task::new(10)
            .cancellable(&stop, None)
            .text(Path::new("sleep"), &["8"]);
        assert_eq!(result.unwrap_err(), command::CANCELLED);
    });
    assert!(start.elapsed().as_secs() < 4);
    let timeout = Task::new(1).text(Path::new("sleep"), &["8"]);
    assert!(timeout.unwrap_err().contains("超时"));
    let paused = Task::new(5)
        .cancellable(&AtomicBool::new(false), Some(&stop))
        .check();
    assert_eq!(paused.unwrap_err(), command::PAUSED);
}

#[cfg(all(feature = "sdk-tests", unix))]
#[test]
fn android_sdk_resources_via_real_dd_and_aapt() {
    let root = TestDir::new();
    let path = PathBuf::from(std::env::var_os("ANDROID_HOME").expect("必须设置 ANDROID_HOME"))
        .join("platforms/android-35/android.jar");
    let length = path.metadata().unwrap().len();
    let catalog = device::InstalledApp {
        package_name: "android".into(),
        base_apk_path: path.display().to_string(),
        version_code: Some("35".into()),
    };
    let task = Task::new(30);
    let tool = presentation::aapt_path().expect("需要 Android SDK Build Tools");
    let mut count = 0;
    let mut reader = remote::ApkReader::new(length, |offset, size| {
        count += 1;
        let args = remote::dd_args(path.to_str().unwrap(), offset, size);
        task.run(Path::new("dd"), &args.each_ref().map(String::as_str), size)
    });
    let (partial, warning) =
        presentation::inspect(&mut reader, &catalog, &task, Some(&tool), &root.0).unwrap();
    assert_eq!(warning, None);
    let full = presentation::aapt_info(&task, &tool, &path).unwrap();
    assert_eq!(partial.label, full.label);
    assert!(partial.label.is_some());
    assert!(partial.icon_data_url.is_some());
    assert!(reader.transferred < length / 2);
    let bytes = reader.transferred;
    println!("SDK 35 资源包共 {length} 字节，按需读取 {bytes} 字节，dd 执行 {count} 次");
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 0);
}
