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
fn cache_matches_exact_user_device_version_path_and_icon_revision() {
    let dir = TestDir::new();
    let root = &dir.0;
    let source = catalog();
    let key = |c: &Catalog| cache::Key::new(c, &c.apps[0]);
    let data = Presentation {
        background: None,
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
    let cache_path = fs::read_dir(root).unwrap().next().unwrap().unwrap().path();
    let mut old: serde_json::Value =
        serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
    old["key"]["icon_revision"] = 1.into();
    fs::write(&cache_path, old.to_string()).unwrap();
    assert!(key(&source).read(root).unwrap().is_none());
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
    let key = cache::Key::new(&c, &c.apps[0]);
    key.write(
        &dir.0,
        &Presentation {
            background: None,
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
    let data = presentation::Icons::default()
        .inspect(&mut reader, "org.example", true)
        .unwrap()
        .unwrap();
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
fn oversized_icons_produce_no_data_url() {
    let bytes = resources(&vec![0; 1024 * 1024 + 1]);
    let err = presentation::Icons::default()
        .inspect(Cursor::new(bytes), "org.example", true)
        .unwrap_err();
    assert!(err.contains("超过限制"));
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
fn android_sdk_resources_via_real_dd_without_aapt() {
    let root = TestDir::new();
    let path = PathBuf::from(std::env::var_os("ANDROID_HOME").expect("必须设置 ANDROID_HOME"))
        .join("platforms/android-35/android.jar");
    let length = path.metadata().unwrap().len();
    let task = Task::new(30);
    let mut count = 0;
    let mut reader = remote::ApkReader::new(length, |offset, size| {
        count += 1;
        remote::read_local_page(&task, path.to_str().unwrap(), offset, size)
    });
    let partial = presentation::Icons::default()
        .inspect(&mut reader, "android", true)
        .unwrap()
        .unwrap();
    assert!(partial.icon_data_url.is_some());
    assert!(reader.transferred < length / 2);
    let bytes = reader.transferred;
    println!("SDK 35 资源包共 {length} 字节，按需读取 {bytes} 字节，dd 执行 {count} 次");
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 0);
}

#[test]
fn combined_listing_requires_the_actual_user() {
    let listing = "package:/data/app/~~x==/a-b==/base.apk=org.example versionCode:1";
    let response = format!("10\r\n{listing}");
    let (id, rows) = device::split_user_list(&response).unwrap();
    assert_eq!(id, 10);
    assert_eq!(rows, listing);
    assert!(device::split_user_list(listing).is_err());
    assert!(device::split_user_list("error\n").is_err());
    assert!(device::may_contain_icons(
        "/data/app/x/split_config.xxhdpi.apk"
    ));
    assert!(!device::may_contain_icons(
        "/data/app/x/split_config.arm64_v8a.apk"
    ));
}

#[cfg(all(feature = "sdk-tests", unix))]
#[test]
fn shortened_resource_names_and_adaptive_layers_use_manifest_references() {
    let root = TestDir::new();
    let res = root.0.join("res");
    for dir in ["drawable", "values", "mipmap-anydpi-v26"] {
        fs::create_dir_all(res.join(dir)).unwrap();
    }
    fs::write(res.join("drawable/art.png"), ICON).unwrap();
    fs::write(
        res.join("drawable/notification_icon.png"),
        include_bytes!("../icons/64x64.png"),
    )
    .unwrap();
    fs::write(
        res.join("values/colors.xml"),
        r##"<resources><color name="brand">#123456</color></resources>"##,
    )
    .unwrap();
    fs::write(res.join("mipmap-anydpi-v26/badge.xml"),r#"<adaptive-icon xmlns:android="http://schemas.android.com/apk/res/android"><background android:drawable="@color/brand"/><foreground android:drawable="@drawable/art"/></adaptive-icon>"#).unwrap();
    fs::write(root.0.join("AndroidManifest.xml"),r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="org.example.icon"><uses-sdk android:minSdkVersion="26"/><application android:hasCode="false" android:icon="@mipmap/badge"/></manifest>"#).unwrap();
    let platform = PathBuf::from(std::env::var_os("ANDROID_HOME").unwrap())
        .join("platforms/android-35/android.jar");
    let aapt2 = xapk::aapt_path().unwrap().with_file_name("aapt2");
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
            "res.zip",
        ],
        vec![
            "optimize",
            "--shorten-resource-paths",
            "--collapse-resource-names",
            "-o",
            "short.apk",
            "base.apk",
        ],
    ] {
        assert!(std::process::Command::new(&aapt2)
            .args(args)
            .current_dir(&root.0)
            .status()
            .unwrap()
            .success());
    }
    let mut original = zip::ZipArchive::new(File::open(root.0.join("base.apk")).unwrap()).unwrap();
    let mut expected = Vec::new();
    original
        .by_name("res/drawable/art.png")
        .unwrap()
        .read_to_end(&mut expected)
        .unwrap();
    let short = root.0.join("short.apk");
    let shortened = zip::ZipArchive::new(File::open(&short).unwrap()).unwrap();
    assert!(shortened.index_for_name("res/drawable/art.png").is_none());
    let icon = presentation::Icons::default()
        .inspect(File::open(short).unwrap(), "org.example.icon", true)
        .unwrap()
        .unwrap();
    assert_eq!(
        icon.icon_data_url.unwrap(),
        format!("data:image/png;base64,{}", STANDARD.encode(expected))
    );
    assert_eq!(icon.background.as_deref(), Some("#123456ff"));
}

#[cfg(all(feature = "sdk-tests", unix))]
#[test]
fn density_split_resolves_base_icon_id() {
    let root = TestDir::new();
    let res = root.0.join("res/drawable-xxhdpi");
    fs::create_dir_all(&res).unwrap();
    fs::write(res.join("badge.png"), ICON).unwrap();
    fs::write(root.0.join("AndroidManifest.xml"),r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="org.example.icon"><uses-sdk android:minSdkVersion="26"/><application android:hasCode="false" android:icon="@drawable/badge"/></manifest>"#).unwrap();
    let platform = PathBuf::from(std::env::var_os("ANDROID_HOME").unwrap())
        .join("platforms/android-35/android.jar");
    let aapt2 = xapk::aapt_path().unwrap().with_file_name("aapt2");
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
            "split_config.xxhdpi.apk:xxhdpi",
            "res.zip",
        ],
    ] {
        assert!(std::process::Command::new(&aapt2)
            .args(args)
            .current_dir(&root.0)
            .status()
            .unwrap()
            .success());
    }
    let mut icons = presentation::Icons::default();
    let base = File::open(root.0.join("base.apk")).unwrap();
    assert_eq!(icons.inspect(base, "org.example.icon", true).unwrap(), None);
    let split = File::open(root.0.join("split_config.xxhdpi.apk")).unwrap();
    let image = icons
        .inspect(split, "org.example.icon", false)
        .unwrap()
        .unwrap();
    assert!(image
        .icon_data_url
        .unwrap()
        .starts_with("data:image/png;base64,"));
}
